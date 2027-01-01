//! Every order in which a session can go and come back, against a seat that behaves as logind does.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use poise_types::input::{Device, DeviceType, Input};
use proptest::prelude::*;

use super::*;
use crate::session::{Session, is_alive};

/// What the kernel and logind know. A device is a socket: it is dead once the other end is closed.
#[derive(Default)]
struct World {
    /// Node -> its place, for what is plugged in.
    plugged: BTreeMap<PathBuf, PathBuf>,
    plugs: usize,
    /// Our session is in front.
    front: bool,
    /// The card takes what we show.
    card: bool,
    /// The seat leaves the card's lock to us. logind and seatd do not.
    lock_is_ours: bool,
    /// What the seat said last was that the session is away.
    told_away: bool,
    /// The other ends of what is open.
    open: Vec<(PathBuf, RawFd, UnixStream)>,
    said: VecDeque<Signal>,
    unanswered: usize,
    refuses: BTreeSet<PathBuf>,
    in_use: bool,
    answered_in_use: bool,
    /// The word that the session is back was heard.
    told_back: bool,
}

type Shared = Rc<RefCell<World>>;

impl World {
    fn plug(&mut self, node: &str) {
        self.plugs += 1;
        let place = format!("/sys/{}/{node}", self.plugs).into();
        self.plugged.insert(node.into(), place);
    }

    fn unplug(&mut self, node: &str) {
        let node = PathBuf::from(node);
        self.plugged.remove(&node);
        self.open.retain(|(n, ..)| *n != node);
    }

    /// Another console is in front.
    fn take(&mut self) {
        self.front = false;
        self.card = false;
        self.open.clear();
    }

    fn give(&mut self) {
        self.front = true;
        self.card = true;
    }

    /// The seat looks who is in front, and speaks when that changed since it last did.
    fn word(&mut self) {
        if self.told_away == self.front {
            self.say(if self.front {
                Signal::Activate
            } else {
                Signal::Pause
            });
        }
    }

    fn say(&mut self, signal: Signal) {
        self.unanswered += usize::from(signal == Signal::Pause);
        self.told_away = signal == Signal::Pause;
        self.said.push_back(signal);
    }
}

struct Logind(Shared);

impl Session for Logind {
    fn seat(&self) -> String {
        "seat0".to_owned()
    }

    fn open(&mut self, node: &Path) -> io::Result<OwnedFd> {
        let mut world = self.0.borrow_mut();
        if !world.plugged.contains_key(node) {
            return Err(io::Error::from_raw_os_error(libc::ENOENT));
        }
        if world.refuses.contains(node) {
            return Err(io::Error::from_raw_os_error(libc::EBUSY));
        }
        let (ours, theirs) = UnixStream::pair()?;
        let fd = OwnedFd::from(ours);
        // logind gives a device to a session behind another one too, dead.
        if world.front {
            world.open.push((node.to_owned(), fd.as_raw_fd(), theirs));
        }
        Ok(fd)
    }

    fn close(&mut self, fd: OwnedFd) {
        let raw = fd.as_raw_fd();
        self.0.borrow_mut().open.retain(|(_, f, _)| *f != raw);
    }

    fn switch_vt(&mut self, _: i32) -> io::Result<()> {
        Ok(())
    }

    fn take_signal(&mut self) -> Option<Signal> {
        let mut world = self.0.borrow_mut();
        let signal = world.said.pop_front();
        world.told_back |= signal == Some(Signal::Activate);
        signal
    }

    fn let_go(&mut self) {
        let mut world = self.0.borrow_mut();
        world.unanswered -= 1;
        world.answered_in_use |= world.in_use;
    }

    fn take_card(&mut self, _: BorrowedFd<'_>) -> io::Result<()> {
        let mut world = self.0.borrow_mut();
        if !world.lock_is_ours || !world.front {
            return Err(io::Error::from_raw_os_error(libc::EACCES));
        }
        world.card = true;
        Ok(())
    }

    fn give_card(&mut self, _: BorrowedFd<'_>) -> io::Result<()> {
        let mut world = self.0.borrow_mut();
        if !world.lock_is_ours {
            return Err(io::Error::from_raw_os_error(libc::EACCES));
        }
        world.card = false;
        Ok(())
    }

    fn has_card(&self, _: BorrowedFd<'_>) -> bool {
        self.0.borrow().card
    }
}

/// As libinput: it lets go of a device that is dead when it reads it, opens all that udev has, and says
/// nothing of one that did not open.
struct Fake {
    world: Shared,
    opener: Rc<RefCell<Opener>>,
    running: bool,
    /// The places that udev has spoken of.
    seen: BTreeSet<PathBuf>,
    open: BTreeMap<PathBuf, (OwnedFd, DeviceId, PathBuf)>,
    events: VecDeque<InputEvent>,
}

impl Fake {
    fn event(&mut self, device: DeviceId, input: Input) {
        let time = Duration::ZERO;
        self.events.push_back(InputEvent {
            device,
            time,
            input,
        });
    }

    fn add(&mut self, node: &Path, place: PathBuf) {
        self.seen.insert(place.clone());
        let Ok(fd) = self.opener.borrow_mut().open(node) else {
            return;
        };
        // It asks the device what it is, which a dead one does not answer.
        if !is_alive(fd.as_fd()) {
            self.opener.borrow_mut().close(fd);
            return;
        }
        let id = DeviceId::unique();
        self.open.insert(node.to_owned(), (fd, id, place));
        let device = Device {
            name: node.display().to_string(),
            vendor: 1,
            product: 1,
            types: vec![DeviceType::Keyboard],
            builtin: false,
            size_mm: None,
            configurable: true,
        };
        self.event(id, Input::Added(Box::new(device)));
    }

    fn remove(&mut self, node: &Path) {
        if let Some((fd, id, _)) = self.open.remove(node) {
            self.opener.borrow_mut().close(fd);
            self.event(id, Input::Removed);
        }
    }

    /// What udev says since the last time.
    fn hotplug(&mut self) {
        let plugged = self.world.borrow().plugged.clone();
        let known: Vec<_> = self
            .open
            .iter()
            .map(|(n, (.., p))| (n.clone(), p.clone()))
            .collect();
        for (node, place) in known {
            if plugged.get(&node) != Some(&place) {
                self.remove(&node);
            }
        }
        for (node, place) in plugged {
            if !self.seen.contains(&place) {
                self.add(&node, place);
            }
        }
    }
}

impl Reader for Fake {
    fn dispatch(&mut self) {
        if !self.running {
            return;
        }
        let dead = self
            .open
            .iter()
            .filter(|(_, (fd, ..))| !is_alive(fd.as_fd()));
        let dead: Vec<_> = dead.map(|(n, _)| n.clone()).collect();
        for node in dead {
            self.remove(&node);
        }
        self.hotplug();
    }

    fn next(&mut self) -> Option<InputEvent> {
        self.events.pop_front()
    }

    fn close_all(&mut self) {
        self.running = false;
        let all: Vec<_> = self.open.keys().cloned().collect();
        for node in all {
            self.remove(&node);
        }
    }

    fn open_all(&mut self) -> bool {
        self.running = true;
        let plugged = self.world.borrow().plugged.clone();
        for (node, place) in plugged {
            self.add(&node, place);
        }
        true
    }

    fn set(&mut self, _: DeviceId, _: &DeviceSettings) -> Option<DeviceSettings> {
        None
    }

    fn set_lights(&mut self, _: Lights) {}
}

const NODES: [&str; 3] = [
    "/dev/input/event1",
    "/dev/input/event2",
    "/dev/input/event3",
];

/// Whoever uses the devices.
struct User {
    world: Shared,
    devices: Devices,
    now: Instant,
    here: bool,
    has: BTreeMap<DeviceId, String>,
    /// How often the session was away.
    away: usize,
}

impl User {
    fn new(nodes: &[&str]) -> Self {
        let mut world = World {
            in_use: true,
            ..World::default()
        };
        world.give();
        for node in nodes {
            world.plug(node);
        }
        let world = Rc::new(RefCell::new(world));
        let session: SharedSession = Rc::new(RefCell::new(Logind(Rc::clone(&world))));
        let places = Rc::clone(&world);
        let place = move |node: &Path| places.borrow().plugged.get(node).cloned();
        let opener = Rc::new(RefCell::new(Opener::new(
            Rc::clone(&session),
            Box::new(place),
        )));
        let mut reader = Fake {
            world: Rc::clone(&world),
            opener: Rc::clone(&opener),
            running: false,
            seen: BTreeSet::new(),
            open: BTreeMap::new(),
            events: VecDeque::new(),
        };
        reader.open_all();
        let mut this = Self {
            world,
            devices: Devices::new(session, opener, Box::new(reader)),
            now: Instant::now(),
            here: true,
            has: BTreeMap::new(),
            away: 0,
        };
        this.turn();
        this
    }

    fn turn(&mut self) {
        self.devices.readable();
        loop {
            // Any open file is a card here: there is one, and the world knows whose it is.
            let card = io::stdin();
            let cards = std::iter::once(card.as_fd());
            let Some(news) = self.devices.next(self.now, cards) else {
                break;
            };
            match news {
                News::Away => {
                    assert!(self.here, "away twice");
                    self.here = false;
                    self.away += 1;
                    self.world.borrow_mut().in_use = false;
                }
                News::Back => {
                    assert!(!self.here, "back twice");
                    self.here = true;
                    let mut world = self.world.borrow_mut();
                    world.in_use = true;
                    let told = std::mem::take(&mut world.told_back);
                    assert!(
                        told || (world.front && world.card),
                        "back although another session is in front"
                    );
                }
                News::Input(event) => match event.input {
                    Input::Added(device) => {
                        assert!(self.here, "a device while the session is away");
                        self.has.insert(event.device, device.name);
                    }
                    _ => assert!(self.has.remove(&event.device).is_some()),
                },
            }
            assert_eq!(self.devices.is_here(), self.here);
        }
        let world = self.world.borrow();
        assert_eq!(world.unanswered, 0, "the seat still waits for an answer");
        assert!(
            !world.answered_in_use,
            "answered while the cards were in use"
        );
    }

    fn wait(&mut self, time: Duration) {
        // What is dead by now wakes it at once.
        self.turn();
        let end = self.now + time;
        while let Some(wake) = self
            .devices
            .wake_in(self.now)
            .filter(|w| self.now + *w <= end)
        {
            // No turn for nothing, and none that never ends.
            self.now += wake.max(Duration::from_millis(1));
            self.turn();
        }
        self.now = end;
        self.turn();
    }

    /// Our session is in front, and everybody knows. Then all works.
    fn settle(&mut self) {
        {
            let mut world = self.world.borrow_mut();
            world.refuses.clear();
            world.give();
            world.word();
        }
        self.wait(Duration::from_secs(10));
        self.works();
        let away = self.away;
        self.wait(Duration::from_secs(600));
        self.works();
        assert_eq!(self.away, away, "it goes on for nothing");
        assert_eq!(
            self.devices.wake_in(self.now),
            None,
            "something wakes it for nothing"
        );
    }

    fn works(&self) {
        assert!(self.here);
        assert_eq!(self.devices.ids().len(), self.has.len());
        let world = self.world.borrow();
        let plugged: Vec<_> = world.plugged.keys().collect();
        let mut alive: Vec<_> = world.open.iter().map(|(node, ..)| node).collect();
        alive.sort();
        assert_eq!(alive, plugged, "the devices that are open and alive");
        let mut has: Vec<_> = self.has.values().map(PathBuf::from).collect();
        has.sort();
        assert_eq!(
            has.iter().collect::<Vec<_>>(),
            plugged,
            "the devices that were told of"
        );
    }
}

#[test]
fn an_ordinary_switch() {
    let mut user = User::new(&NODES);
    user.works();
    user.world.borrow_mut().take();
    user.world.borrow_mut().word();
    user.turn();
    assert!(!user.here);
    assert!(user.has.is_empty(), "nothing stays held");
    user.wait(Duration::from_secs(3600));
    assert!(!user.here);
    user.settle();
    assert_eq!(user.away, 1);
}

/// A seat for tests does not touch the card's lock. The next session finds it free, and we have it
/// again by the time we draw.
#[test]
fn a_seat_that_leaves_the_lock_of_the_card_to_us() {
    let mut user = User::new(&NODES);
    user.world.borrow_mut().lock_is_ours = true;
    user.world.borrow_mut().front = false;
    user.world.borrow_mut().word();
    user.turn();
    assert!(!user.here && !user.world.borrow().card);
    user.world.borrow_mut().front = true;
    user.world.borrow_mut().word();
    user.turn();
    assert!(user.here && user.world.borrow().card);
    user.works();
}

/// 31 December: the console was ours again before logind looked, so it said nothing.
#[test]
fn a_switch_that_nobody_told_of() {
    let mut user = User::new(&NODES);
    user.world.borrow_mut().take();
    user.wait(Duration::from_secs(30));
    user.world.borrow_mut().give();
    user.wait(SLOWEST_LOOK);
    user.works();
    user.settle();
    assert_eq!(user.away, 1);
}

/// The reader lets go of them only once it reads them.
#[test]
fn a_switch_there_and_back_while_we_stood_still() {
    let mut user = User::new(&NODES);
    user.world.borrow_mut().take();
    user.world.borrow_mut().give();
    user.wait(FIRST_LOOK);
    user.works();
    user.world.borrow_mut().take();
    user.world.borrow_mut().word();
    user.world.borrow_mut().give();
    user.world.borrow_mut().word();
    user.turn();
    user.works();
    user.settle();
}

/// It was never said to be there, and is dead when it is opened.
#[test]
fn a_device_that_is_plugged_in_during_a_switch_that_nobody_told_of() {
    let mut user = User::new(&[]);
    user.world.borrow_mut().take();
    user.world.borrow_mut().plug(NODES[0]);
    user.turn();
    user.world.borrow_mut().give();
    user.settle();
}

#[test]
fn an_unplugged_device_is_no_switch() {
    let mut user = User::new(&NODES);
    user.world.borrow_mut().unplug(NODES[0]);
    user.turn();
    assert_eq!(user.has.len(), 2);
    // Another one gets its name at once.
    user.world.borrow_mut().unplug(NODES[1]);
    user.world.borrow_mut().plug(NODES[1]);
    user.turn();
    user.settle();
    assert_eq!(user.away, 0);
}

#[test]
fn a_device_that_the_seat_does_not_open_at_first() {
    let mut user = User::new(&NODES);
    user.world.borrow_mut().refuses.insert(NODES[2].into());
    user.world.borrow_mut().unplug(NODES[2]);
    user.world.borrow_mut().plug(NODES[2]);
    user.wait(Duration::from_secs(5));
    assert_eq!(user.has.len(), 2, "the others stay");
    user.settle();
    assert_eq!(user.away, 0, "the screens stay as they are");
}

#[test]
fn a_device_that_never_opens_is_left_alone() {
    let mut user = User::new(&NODES);
    user.world.borrow_mut().refuses.insert(NODES[2].into());
    user.world.borrow_mut().unplug(NODES[2]);
    user.world.borrow_mut().plug(NODES[2]);
    user.wait(REFUSED_FOR * 2);
    assert_eq!(user.devices.wake_in(user.now), None);
}

#[derive(Debug, Clone)]
enum Step {
    Take,
    Give,
    /// The devices, and not yet the card.
    GiveDevices,
    GiveCard,
    /// The seat says what is so.
    Word,
    /// It says so once more.
    SameWord,
    /// It says late what is over.
    BothWords,
    Plug(usize),
    Unplug(usize),
    Refuse(usize, bool),
    Turn,
    Wait(u64),
}

fn step() -> impl Strategy<Value = Step> {
    let node = 0..NODES.len();
    prop_oneof![
        3 => Just(Step::Take),
        3 => Just(Step::Give),
        1 => Just(Step::GiveDevices),
        1 => Just(Step::GiveCard),
        1 => Just(Step::SameWord),
        3 => Just(Step::Word),
        1 => Just(Step::BothWords),
        1 => node.clone().prop_map(Step::Plug),
        1 => node.clone().prop_map(Step::Unplug),
        1 => (node, any::<bool>()).prop_map(|(n, on)| Step::Refuse(n, on)),
        3 => Just(Step::Turn),
        2 => (0..1000_u64).prop_map(Step::Wait),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    /// Whatever happens, and whatever is said of it: once it is over, every device works.
    #[test]
    fn whatever_happens_every_device_works_afterwards(
        plugged in prop::collection::vec(0..NODES.len(), 0..3),
        steps in prop::collection::vec(step(), 0..30),
    ) {
        let nodes: BTreeSet<_> = plugged.iter().map(|i| NODES[*i]).collect();
        let mut user = User::new(&nodes.into_iter().collect::<Vec<_>>());
        for step in steps {
            let world = Rc::clone(&user.world);
            let mut world = world.borrow_mut();
            match step {
                Step::Take => world.take(),
                Step::Give => world.give(),
                Step::GiveDevices => world.front = true,
                Step::GiveCard => world.card = true,
                Step::SameWord => {
                    let same = if world.told_away { Signal::Pause } else { Signal::Activate };
                    world.say(same);
                }
                Step::Word => world.word(),
                Step::BothWords => {
                    if world.front && !world.told_away {
                        world.say(Signal::Pause);
                        world.say(Signal::Activate);
                    }
                }
                Step::Plug(i) => {
                    if !world.plugged.contains_key(Path::new(NODES[i])) {
                        world.plug(NODES[i]);
                    }
                }
                Step::Unplug(i) => world.unplug(NODES[i]),
                Step::Refuse(i, true) => { world.refuses.insert(NODES[i].into()); }
                Step::Refuse(i, false) => { world.refuses.remove(Path::new(NODES[i])); }
                Step::Turn => { drop(world); user.turn(); }
                Step::Wait(ms) => { drop(world); user.wait(Duration::from_millis(ms)); }
            }
        }
        user.settle();
    }
}
