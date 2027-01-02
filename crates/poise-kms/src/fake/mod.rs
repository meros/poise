//! A card for tests. It takes and refuses what the kernel does, shows a commit at the next refresh
//! of a clock that the test moves, and can be told to be as odd as a real driver.
//!
//! [`compare`] asks a real card the same questions, so that this one is not kinder.

pub mod compare;
pub(crate) mod models;
mod monitor;

use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use drm::control::{AtomicCommitFlags as Flags, connector, crtc, framebuffer, plane};
use poise_buffer::{Dmabuf, Format, Fourcc, Modifier, fake as memory, format};
use rustix::event::{EventfdFlags, eventfd};
use rustix::io::Errno;

use crate::kernel::{Flip, Kernel};
use crate::plan::LINK_GOOD;
use crate::ports::{About, Port};
use crate::properties::{Kind, Objects, Property, named};
use crate::request::Request;
use models::object;
pub use models::{Driver, Model};
pub use monitor::Monitor;

/// The card and its handle in one: clones are the same card.
#[derive(Clone)]
pub struct FakeCard(Arc<Mutex<Inner>>);

/// How the driver of a [`FakeCard`] answers for a commit that the kernel itself would take. `None`:
/// it takes it.
type Rule = Box<dyn Fn(&Attempt) -> Option<Errno> + Send>;

struct Inner {
    objects: Objects,
    /// Those that a connector does not reach. All others it does.
    unreached: HashSet<(connector::Handle, crtc::Handle)>,
    about: About,
    /// By the connector, with the name of each.
    monitors: Vec<(connector::Handle, String, Option<Monitor>)>,
    clock: Duration,
    /// When each lit screen started its first refresh.
    lit_at: HashMap<crtc::Handle, Duration>,
    waiting: Vec<Waiting>,
    events: Vec<Flip>,
    /// Can be read while there are `events`.
    news: OwnedFd,
    odd: VecDeque<Odd>,
    refuse: VecDeque<Errno>,
    rules: Vec<Rule>,
    /// What every call that changes something answers.
    away: Option<Errno>,
    last_id: u32,
    blobs: Things<Vec<u8>>,
    framebuffers: Things<Buffer>,
    /// Linux 6.8 or later.
    closes: bool,
    /// A flip says which refresh it was.
    numbers_flips: bool,
    calls: Calls,
}

/// What the kernel gives a number, and what it was. A thing that is shown outlives its number.
struct Things<T> {
    all: HashMap<u32, T>,
    live: HashSet<u32>,
}

#[derive(Debug, Clone, Copy)]
struct Buffer {
    size: (u32, u32),
    format: Format,
}

/// A commit that is not on its screen yet.
#[derive(Debug, Clone, Copy)]
struct Waiting {
    crtc: crtc::Handle,
    /// `None`: nobody asked to be told.
    number: Option<u64>,
    /// `None`: it never is.
    due: Option<Duration>,
    odd: Option<Odd>,
    /// The kernel waited long enough, and takes the next commit.
    given_up: bool,
}

/// What some drivers do with a flip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Odd {
    /// It never comes, unless the test calls [`FakeCard::let_go`].
    Never,
    NoTime,
    NoSequence,
    Twice,
}

/// How often the kernel was asked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Calls {
    pub tests: u32,
    pub commits: u32,
    pub framebuffers: u32,
    /// Connectors that changed between SDR and HDR colours, which makes a real screen black for a moment.
    pub signals: u32,
}

/// A commit, for a rule.
#[derive(Debug)]
pub struct Attempt {
    /// It is only asked whether it would work.
    pub test: bool,
    /// The names of the properties it sets, to anything but "none".
    pub sets: Vec<String>,
    /// All lit screens, as they would be.
    pub screens: Vec<Seen>,
}

impl Attempt {
    #[must_use]
    pub fn sets(&self, name: &str) -> bool {
        self.sets.iter().any(|set| set == name)
    }
}

/// What somebody in front of a lit screen would see, or could measure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    pub screen: crtc::Handle,
    pub connectors: Vec<connector::Handle>,
    pub size: (u32, u32),
    pub refresh_period: Duration,
    pub vrr: bool,
    /// The steps of the ramp. `None`: colours go out as they are.
    pub gamma: Option<usize>,
    pub hdr: bool,
    pub max_bpc: Option<u64>,
    /// `false`: the cable gives no picture.
    pub link_good: bool,
    pub layers: Vec<SeenLayer>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeenLayer {
    pub plane: plane::Handle,
    pub buffer: (u32, u32),
    pub format: Format,
    /// x, y, width, height; the first four with 16 bits after the point.
    pub crop: [u32; 4],
    pub place: [i32; 4],
    pub rotation: u64,
    pub alpha: Option<u64>,
}

const INVALID: Errno = Errno::INVAL;
/// How long the kernel waits for a flip that does not come before it goes on.
const GIVES_UP_AFTER: Duration = Duration::from_secs(10);

impl FakeCard {
    /// A monitor is on each of its connectors, `DP-1` and `DP-2`.
    ///
    /// # Panics
    ///
    /// The process has too many open files.
    #[must_use]
    pub fn new(model: Model) -> Self {
        let objects = model.objects();
        let connectors = objects.connectors.iter().zip(1..);
        let monitors = connectors.map(|(c, n)| (c.0, format!("DP-{n}"), Some(Monitor::default())));
        let flags = EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK;
        Self(Arc::new(Mutex::new(Inner {
            monitors: monitors.collect(),
            objects,
            about: About {
                driver: "fake".to_owned(),
                pointer: (64, 64),
                tears: model == Model::Full,
            },
            news: eventfd(0, flags).expect("a file descriptor"),
            unreached: HashSet::new(),
            clock: Duration::from_secs(1),
            lit_at: HashMap::new(),
            waiting: Vec::new(),
            events: Vec::new(),
            odd: VecDeque::new(),
            refuse: VecDeque::new(),
            rules: Vec::new(),
            away: None,
            last_id: 200,
            blobs: Things::default(),
            framebuffers: Things::default(),
            closes: true,
            numbers_flips: true,
            calls: Calls::default(),
        })))
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        // A test that failed in a rule is over anyway.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Time goes by, and screens refresh.
    pub fn advance(&self, by: Duration) {
        let mut inner = self.inner();
        inner.clock += by;
        inner.refresh();
    }

    /// `CLOCK_MONOTONIC`, for this card.
    #[must_use]
    pub fn now(&self) -> Duration {
        self.inner().clock
    }

    /// When the next commit that waits is on its screen.
    #[must_use]
    pub fn next_flip(&self) -> Option<Duration> {
        self.inner().waiting.iter().filter_map(|w| w.due).min()
    }

    /// The next commit that is no test gets this answer. More than one: those after it.
    pub fn refuse_next(&self, errno: Errno) {
        self.inner().refuse.push_back(errno);
    }

    /// [`Model::Full`] with this driver.
    pub fn with_driver(driver: Driver) -> Self {
        let card = Self::new(Model::Full);
        card.rule(move |attempt| driver.refuses(attempt));
        card.inner().numbers_flips = driver != Driver::NoFences;
        card
    }

    /// From now on the driver asks this too, for tests and commits.
    pub fn rule(&self, rule: impl Fn(&Attempt) -> Option<Errno> + Send + 'static) {
        self.inner().rules.push(Box::new(rule));
    }

    /// The driver is odd about the next flip. More than one: those after it.
    pub fn odd_flip(&self, odd: Odd) {
        self.inner().odd.push_back(odd);
    }

    /// The flips that never came do now.
    pub fn let_go(&self) {
        let mut inner = self.inner();
        let now = inner.clock;
        for waiting in inner.waiting.iter_mut().filter(|w| w.due.is_none()) {
            waiting.due = Some(now);
        }
        inner.refresh();
    }

    /// From now on it is that of a Linux before 6.8, which takes a framebuffer only together with the
    /// picture on the screen.
    pub fn cannot_close(&self) {
        self.inner().closes = false;
    }

    /// Another session gets the card.
    pub fn pause(&self) {
        self.inner().away = Some(Errno::ACCESS);
    }

    /// The card comes back, as the other session left it.
    pub fn resume(&self) {
        self.inner().away = None;
    }

    /// The card is pulled out.
    pub fn unplug(&self) {
        self.inner().away = Some(Errno::NODEV);
    }

    /// Another program sets a property.
    ///
    /// # Panics
    ///
    /// There is none with this name.
    pub fn meddle(&self, object: impl Into<drm::control::RawResourceHandle>, name: &str, to: u64) {
        let object = u32::from(object.into());
        let mut inner = self.inner();
        let property = inner.objects.of(object).and_then(|all| {
            let mut all = all.iter_mut();
            all.find(|p| p.name == name)
        });
        property.expect("a property of the card").value = to;
    }

    /// What a property is set to.
    ///
    /// # Panics
    ///
    /// There is none with this name.
    #[must_use]
    pub fn value(&self, object: impl Into<drm::control::RawResourceHandle>, name: &str) -> u64 {
        let mut inner = self.inner();
        let all = inner.objects.of(u32::from(object.into()));
        let property = all.and_then(|all| named(all, name));
        property.expect("a property of the card").value
    }

    /// The cable of `connector` stops carrying the picture.
    pub fn break_link(&self, connector: connector::Handle) {
        self.meddle(connector, "link-status", LINK_GOOD + 1);
    }

    /// The connector with this name.
    ///
    /// # Panics
    ///
    /// There is none.
    #[must_use]
    pub fn connector(&self, name: &str) -> connector::Handle {
        let inner = self.inner();
        let found = inner.monitors.iter().find(|m| m.1 == name);
        found.expect("a connector of the card").0
    }

    /// Plugs `monitor` into `connector`, or pulls out the one that is there. Whoever drives the card has
    /// to be told to look.
    pub fn plug(&self, connector: connector::Handle, monitor: Option<Monitor>) {
        let mut inner = self.inner();
        let mut all = inner.monitors.iter_mut();
        if let Some(port) = all.find(|m| m.0 == connector) {
            port.2 = monitor;
        }
    }

    /// The screen that drives `connector`.
    #[must_use]
    pub fn screen_of(&self, connector: connector::Handle) -> Option<crtc::Handle> {
        let inner = self.inner();
        let screens = inner.objects.crtcs.iter().map(|c| c.0);
        screens.into_iter().find(|screen| {
            let mut on = inner.connectors_on(&inner.objects, *screen);
            on.any(|c| c.0 == connector)
        })
    }

    /// Plugs in a dock: one more connector, with nothing on it.
    ///
    /// # Panics
    ///
    /// Never: each model has a connector to copy.
    #[must_use]
    pub fn add_connector(&self) -> connector::Handle {
        let mut inner = self.inner();
        inner.last_id += 1;
        let id = object(inner.last_id);
        let mut like = inner
            .objects
            .connectors
            .first()
            .expect("a connector")
            .1
            .clone();
        for property in &mut like {
            property.value = 0;
        }
        inner.objects.connectors.push((id, like));
        let name = format!("DP-{}", inner.monitors.len() + 1);
        inner.monitors.push((id, name, None));
        id
    }

    /// Pulls that dock out. Its connector is gone at once.
    pub fn remove_connector(&self, connector: connector::Handle) {
        let mut inner = self.inner();
        inner.objects.connectors.retain(|c| c.0 != connector);
        inner.monitors.retain(|m| m.0 != connector);
    }

    /// Whether `connector` can be on `screen`, which changes with what else hangs on a USB-C port.
    pub fn reaches(&self, connector: connector::Handle, screen: crtc::Handle, yes: bool) {
        let mut inner = self.inner();
        if yes {
            inner.unreached.remove(&(connector, screen));
        } else {
            inner.unreached.insert((connector, screen));
        }
    }

    /// `None`: `screen` is dark.
    #[must_use]
    pub fn seen(&self, screen: crtc::Handle) -> Option<Seen> {
        let inner = self.inner();
        inner.see(&inner.objects, screen)
    }

    #[must_use]
    pub fn calls(&self) -> Calls {
        self.inner().calls
    }

    /// Framebuffers and blobs that were made and not taken back.
    #[must_use]
    pub fn not_freed(&self) -> (usize, usize) {
        let inner = self.inner();
        (inner.framebuffers.live.len(), inner.blobs.live.len())
    }
}

impl<T> Default for Things<T> {
    fn default() -> Self {
        Self {
            all: HashMap::new(),
            live: HashSet::new(),
        }
    }
}

impl<T> Things<T> {
    fn add(&mut self, id: u32, thing: T) {
        self.all.insert(id, thing);
        self.live.insert(id);
    }

    fn remove(&mut self, id: u32) -> io::Result<()> {
        let was = self.live.remove(&id);
        was.then_some(()).ok_or_else(|| Errno::NOENT.into())
    }
}

fn value(all: &[Property], name: &str) -> u64 {
    named(all, name).map_or(0, |p| p.value)
}

impl Inner {
    /// Another session's card can be read, and one that is pulled out cannot.
    fn is_there(&self) -> io::Result<()> {
        match self.away {
            Some(Errno::NODEV) => Err(Errno::NODEV.into()),
            _ => Ok(()),
        }
    }

    fn connectors_on<'a>(
        &self,
        objects: &'a Objects,
        screen: crtc::Handle,
    ) -> impl Iterator<Item = &'a (connector::Handle, Vec<Property>)> + use<'a> {
        let screen = u64::from(u32::from(screen));
        let all = objects.connectors.iter();
        all.filter(move |c| value(&c.1, "CRTC_ID") == screen)
    }

    fn period(&self, properties: &[Property]) -> Option<Duration> {
        let mode = self.blobs.all.get(&(value(properties, "MODE_ID") as u32))?;
        let short = |at: usize| u64::from(u16::from_ne_bytes([mode[at], mode[at + 1]]));
        let clock = u32::from_ne_bytes([mode[0], mode[1], mode[2], mode[3]]);
        let pixels = short(10) * short(20);
        Some(Duration::from_nanos(
            pixels * 1_000_000 / u64::from(clock.max(1)),
        ))
    }

    fn see(&self, objects: &Objects, screen: crtc::Handle) -> Option<Seen> {
        let all = &objects.crtcs.iter().find(|c| c.0 == screen)?.1;
        if value(all, "ACTIVE") == 0 {
            return None;
        }
        let mode = self.blobs.all.get(&(value(all, "MODE_ID") as u32))?;
        let short = |at: usize| u32::from(u16::from_ne_bytes([mode[at], mode[at + 1]]));
        let on: Vec<_> = self.connectors_on(objects, screen).collect();
        let connector = on.first().map_or(&[][..], |c| &c.1);
        let number = u64::from(u32::from(screen));
        let planes = objects.planes.iter();
        let layers = planes.filter(|p| value(&p.1, "CRTC_ID") == number);
        let layers = layers.filter_map(|(plane, all)| {
            let buffer = self.framebuffers.all.get(&(value(all, "FB_ID") as u32))?;
            let four = |names: [&str; 4]| names.map(|name| value(all, name));
            Some(SeenLayer {
                plane: plane.id,
                buffer: buffer.size,
                format: buffer.format,
                crop: four(["SRC_X", "SRC_Y", "SRC_W", "SRC_H"]).map(|v| v as u32),
                place: four(["CRTC_X", "CRTC_Y", "CRTC_W", "CRTC_H"]).map(|v| v as i32),
                rotation: value(all, "rotation"),
                alpha: named(all, "alpha").map(|p| p.value),
            })
        });
        let gamma = self.blobs.all.get(&(value(all, "GAMMA_LUT") as u32));
        Some(Seen {
            screen,
            connectors: on.iter().map(|c| c.0).collect(),
            size: (short(4), short(14)),
            refresh_period: self.period(all)?,
            vrr: value(all, "VRR_ENABLED") == 1,
            gamma: gamma.map(|steps| steps.len() / 8),
            hdr: value(connector, "HDR_OUTPUT_METADATA") != 0,
            max_bpc: named(connector, "max bpc").map(|p| p.value),
            link_good: value(connector, "link-status") == LINK_GOOD,
            layers: layers.collect(),
        })
    }

    /// The refresh after `now`, and its number.
    fn next_refresh(&self, screen: crtc::Handle, now: Duration) -> (Duration, u32) {
        let all = self.objects.crtcs.iter().find(|c| c.0 == screen);
        let period = all.and_then(|c| self.period(&c.1));
        let period = period.unwrap_or(Duration::from_millis(1));
        let from = self.lit_at.get(&screen).copied().unwrap_or(now);
        let done = now.saturating_sub(from).as_nanos() / period.as_nanos().max(1);
        let next = done as u32 + 1;
        (from + period * next, next)
    }

    /// What is due by now is on its screen, and the event is there.
    fn refresh(&mut self) {
        let now = self.clock;
        let (done, waiting) = self
            .waiting
            .drain(..)
            .partition(|w| w.due.is_some_and(|due| due <= now));
        self.waiting = waiting;
        let mut done: Vec<Waiting> = done;
        done.sort_by_key(|w| w.due);
        for waiting in done {
            let (Some(at), Some(number)) = (waiting.due, waiting.number) else {
                continue;
            };
            // The refresh that `at` was the end of.
            let (_, next) = self.next_refresh(waiting.crtc, at);
            let odd = waiting.odd;
            let flip = Flip {
                number,
                crtc: waiting.crtc,
                at: if odd == Some(Odd::NoTime) {
                    Duration::ZERO
                } else {
                    at
                },
                sequence: if odd == Some(Odd::NoSequence) || !self.numbers_flips {
                    0
                } else {
                    next
                },
            };
            let times = if odd == Some(Odd::Twice) { 2 } else { 1 };
            self.events.extend(std::iter::repeat_n(flip, times));
            // It fails only when nobody has read for 2^64 flips.
            let _ = rustix::io::write(&self.news, &1_u64.to_ne_bytes());
        }
    }

    /// A commit that waits lets what is on its way to `screens` be done first.
    fn wait_for(&mut self, screens: &[crtc::Handle]) {
        let ahead = self.waiting.iter().filter(|w| screens.contains(&w.crtc));
        let never = self.clock + GIVES_UP_AFTER;
        let Some(last) = ahead.map(|w| w.due.unwrap_or(never)).max() else {
            return;
        };
        self.clock = self.clock.max(last);
        self.refresh();
        for waiting in self
            .waiting
            .iter_mut()
            .filter(|w| screens.contains(&w.crtc))
        {
            waiting.given_up = true;
        }
    }

    /// The kernel's own rules, and those of the driver. Gives the card as it would be, and the
    /// screens that the request touches.
    fn check(
        &self,
        request: &Request,
        flags: Flags,
    ) -> Result<(Objects, Vec<crtc::Handle>), Errno> {
        let modeset = flags.contains(Flags::ALLOW_MODESET);
        let tear = flags.contains(Flags::PAGE_FLIP_ASYNC);
        let test = flags.contains(Flags::TEST_ONLY);
        let event = flags.contains(Flags::PAGE_FLIP_EVENT);
        if test && event {
            return Err(INVALID);
        }
        let mut next = self.objects.clone();
        let mut sets = Vec::new();
        let mut named_objects = HashSet::new();
        let mut from = 0;
        for (object, count) in request.objects.iter().zip(&request.counts) {
            let to = from + *count as usize;
            let all = next.of(*object).ok_or(Errno::NOENT)?;
            named_objects.insert(*object);
            for i in from..to {
                let mut known = all.iter_mut();
                let id = request.properties[i];
                let property = known.find(|p| p.id == id).ok_or(Errno::NOENT)?;
                let value = request.values[i];
                self.check_value(property, value)?;
                let once = ["FB_ID", "IN_FENCE_FD", "FB_DAMAGE_CLIPS"];
                if tear && !once.contains(&property.name.as_str()) && property.value != value {
                    return Err(INVALID);
                }
                property.value = value;
                let none = if property.name == "IN_FENCE_FD" {
                    u64::MAX
                } else {
                    0
                };
                if value != none {
                    sets.push(property.name.clone());
                }
            }
            from = to;
        }
        let touched = self.touched(&next, &named_objects);
        if event && touched.is_empty() {
            return Err(INVALID);
        }
        self.check_planes(&next)?;
        for screen in &touched {
            let old = self.see(&self.objects, *screen);
            let new = self.check_screen(&next, *screen)?;
            if event && old.is_none() && new.is_none() {
                return Err(INVALID);
            }
            if !modeset && self.is_modeset(&self.objects, &next, *screen) {
                return Err(INVALID);
            }
        }
        let screens = next.crtcs.iter().filter_map(|c| self.see(&next, c.0));
        let attempt = Attempt {
            test: flags.contains(Flags::TEST_ONLY),
            sets,
            screens: screens.collect(),
        };
        match self.rules.iter().find_map(|rule| rule(&attempt)) {
            Some(errno) => Err(errno),
            None => Ok((next, touched)),
        }
    }

    fn check_value(&self, property: &Property, value: u64) -> Result<(), Errno> {
        let ok = match &property.kind {
            Kind::Range(least, most) => (*least..=*most).contains(&value),
            Kind::Signed(least, most) => (*least..=*most).contains(&(value as i64)),
            Kind::Enum(all) => all.iter().any(|v| v.1 == value),
            Kind::Bits(all) => {
                let known: u64 = all.iter().map(|v| 1 << v.1).sum();
                // Turned one way, and mirrored or not.
                value & !known == 0 && (value & 0xf).count_ones() == 1
            }
            Kind::Blob => {
                let id = value as u32;
                let live = value == 0 || self.blobs.live.contains(&id);
                live && match (property.name.as_str(), self.blobs.all.get(&id)) {
                    (_, None) => true,
                    ("MODE_ID", Some(data)) => data.len() == 68,
                    ("GAMMA_LUT" | "DEGAMMA_LUT", Some(data)) => data.len() % 8 == 0,
                    ("HDR_OUTPUT_METADATA", Some(data)) => data.len() == 32,
                    ("FB_DAMAGE_CLIPS", Some(data)) => data.len() % 16 == 0,
                    _ => true,
                }
            }
            Kind::Object => {
                let screens = &self.objects.crtcs;
                value == 0
                    || match property.name.as_str() {
                        "FB_ID" => self.framebuffers.live.contains(&(value as u32)),
                        _ => screens.iter().any(|c| u64::from(u32::from(c.0)) == value),
                    }
            }
        };
        let fixed = property.name == "GAMMA_LUT_SIZE";
        (ok && !fixed).then_some(()).ok_or(INVALID)
    }

    /// The screens that the named objects are on, before and after.
    fn touched(&self, next: &Objects, named_objects: &HashSet<u32>) -> Vec<crtc::Handle> {
        let mut on = HashSet::new();
        for objects in [&self.objects, next] {
            let connectors = objects.connectors.iter().map(|c| (u32::from(c.0), &c.1));
            let planes = objects.planes.iter().map(|p| (u32::from(p.0.id), &p.1));
            for (id, all) in connectors.chain(planes) {
                if named_objects.contains(&id) {
                    on.insert(value(all, "CRTC_ID") as u32);
                }
            }
        }
        let screens = next.crtcs.iter().map(|c| c.0);
        screens
            .filter(|c| {
                [&on, named_objects]
                    .iter()
                    .any(|s| s.contains(&u32::from(*c)))
            })
            .collect()
    }

    fn check_planes(&self, next: &Objects) -> Result<(), Errno> {
        for ((plane, new), (_, old)) in next.planes.iter().zip(&self.objects.planes) {
            let [screen, picture] = ["CRTC_ID", "FB_ID"].map(|name| value(new, name));
            if (screen == 0) != (picture == 0) {
                return Err(INVALID);
            }
            if screen == 0 {
                continue;
            }
            let on = |id: &crtc::Handle| u64::from(u32::from(*id)) == screen;
            let was = value(old, "CRTC_ID");
            if !plane.crtcs.iter().any(on) || (was != 0 && was != screen) {
                return Err(INVALID);
            }
            let buffer = self.framebuffers.all[&(picture as u32)];
            if !plane.formats.contains(&buffer.format) {
                return Err(INVALID);
            }
            let from = |at, length| value(new, at) + value(new, length);
            let (width, height) = buffer.size;
            if from("SRC_X", "SRC_W") > u64::from(width) << 16
                || from("SRC_Y", "SRC_H") > u64::from(height) << 16
            {
                return Err(Errno::NOSPC);
            }
        }
        Ok(())
    }

    fn check_screen(&self, next: &Objects, screen: crtc::Handle) -> Result<Option<Seen>, Errno> {
        let all = next.crtcs.iter().find(|c| c.0 == screen);
        let all = all.map_or(&[][..], |c| &c.1);
        let connectors: Vec<_> = self.connectors_on(next, screen).collect();
        let has_mode = value(all, "MODE_ID") != 0;
        if has_mode == connectors.is_empty() || (value(all, "ACTIVE") == 1 && !has_mode) {
            return Err(INVALID);
        }
        if connectors
            .iter()
            .any(|c| self.unreached.contains(&(c.0, screen)))
        {
            return Err(INVALID);
        }
        Ok(self.see(next, screen))
    }

    /// Whether the screen goes black on the way from `before` to `after`.
    fn is_modeset(&self, before: &Objects, after: &Objects, screen: crtc::Handle) -> bool {
        let (Some(old), Some(new)) = (self.see(before, screen), self.see(after, screen)) else {
            return self.see(before, screen).is_some() != self.see(after, screen).is_some();
        };
        let mode = |objects: &Objects| {
            let all = objects.crtcs.iter().find(|c| c.0 == screen)?;
            let id = value(&all.1, "MODE_ID") as u32;
            self.blobs.all.get(&id).cloned()
        };
        mode(before) != mode(after)
            || old.connectors != new.connectors
            || old.link_good != new.link_good
            || old.max_bpc != new.max_bpc
    }

    fn commit(&mut self, request: &Request, flags: Flags, number: u64) -> Result<(), Errno> {
        let test = flags.contains(Flags::TEST_ONLY);
        if test {
            self.calls.tests += 1;
        } else {
            self.calls.commits += 1;
        }
        if let Some(errno) = self.away {
            return Err(errno);
        }
        let (next, touched) = self.check(request, flags)?;
        if test {
            return Ok(());
        }
        if let Some(errno) = self.refuse.pop_front() {
            return Err(errno);
        }
        let waits = !flags.contains(Flags::NONBLOCK);
        if waits {
            self.wait_for(&touched);
        } else if self
            .waiting
            .iter()
            .any(|w| !w.given_up && touched.contains(&w.crtc))
        {
            return Err(Errno::BUSY);
        }
        let old = std::mem::replace(&mut self.objects, next);
        let signal = |objects: &Objects| -> Vec<(connector::Handle, u64)> {
            let all = objects.connectors.iter();
            all.map(|(id, all)| (*id, value(all, "Colorspace")))
                .collect()
        };
        let (was, is) = (signal(&old), signal(&self.objects));
        self.calls.signals += was.iter().zip(&is).filter(|(was, is)| was != is).count() as u32;
        // The kernel forgets these after each commit.
        for (_, all) in &mut self.objects.planes {
            for property in all {
                match property.name.as_str() {
                    "IN_FENCE_FD" => property.value = u64::MAX,
                    "FB_DAMAGE_CLIPS" => property.value = 0,
                    _ => {}
                }
            }
        }
        for &screen in &touched {
            if self.is_modeset(&old, &self.objects, screen) {
                self.lit_at.insert(screen, self.clock);
            }
            let lit = self.see(&self.objects, screen).is_some();
            let odd = self.odd.pop_front();
            let due = if !lit || flags.contains(Flags::PAGE_FLIP_ASYNC) {
                self.clock
            } else {
                self.next_refresh(screen, self.clock).0
            };
            self.waiting.push(Waiting {
                crtc: screen,
                number: flags.contains(Flags::PAGE_FLIP_EVENT).then_some(number),
                due: (odd != Some(Odd::Never)).then_some(due),
                odd,
                given_up: false,
            });
        }
        if waits {
            // The call itself does not wait for a flip that never comes.
            let ours = self.waiting.iter().filter(|w| touched.contains(&w.crtc));
            if let Some(last) = ours.filter_map(|w| w.due).max() {
                self.clock = self.clock.max(last);
            }
        }
        self.refresh();
        Ok(())
    }
}

impl Kernel for FakeCard {
    fn objects(&self) -> io::Result<Objects> {
        let inner = self.inner();
        inner.is_there()?;
        Ok(inner.objects.clone())
    }

    fn about(&self) -> About {
        self.inner().about.clone()
    }

    fn port(&self, id: connector::Handle, _look: bool) -> io::Result<Port> {
        let inner = self.inner();
        inner.is_there()?;
        let found = inner.monitors.iter().find(|m| m.0 == id);
        let (_, name, monitor) = found.ok_or(Errno::NOENT)?;
        let properties = inner.objects.connectors.iter().find(|c| c.0 == id);
        let all = properties.map_or(&[][..], |c| &c.1);
        let screens = inner.objects.crtcs.iter().map(|c| c.0);
        let screen = value(all, "CRTC_ID");
        Ok(Port {
            id,
            name: name.clone(),
            connected: monitor.is_some(),
            modes: monitor.as_ref().map_or_else(Vec::new, Monitor::timings),
            millimetres: monitor.as_ref().map(|m| m.millimetres),
            screens: screens
                .clone()
                .filter(|s| !inner.unreached.contains(&(id, *s)))
                .collect(),
            screen: screens
                .into_iter()
                .find(|s| u64::from(u32::from(*s)) == screen),
            link_good: named(all, "link-status").map(|p| p.value == LINK_GOOD),
            varies: monitor.as_ref().is_some_and(|m| m.varies),
            edid: monitor.as_ref().map(Monitor::edid),
        })
    }

    fn old_gamma_steps(&self, _screen: crtc::Handle) -> u32 {
        256
    }

    fn pointer_picture(&self, size: (u32, u32), argb: &[u8]) -> io::Result<Dmabuf> {
        let format = Format {
            code: Fourcc::Argb8888,
            modifier: Modifier::Linear,
        };
        let picture = memory::buffer(size, format)?;
        memory::write(&picture, 0, argb)?;
        Ok(picture)
    }

    fn create_blob(&self, data: &[u8]) -> io::Result<u64> {
        let mut inner = self.inner();
        inner.is_there()?;
        inner.last_id += 1;
        let id = inner.last_id;
        inner.blobs.add(id, data.to_vec());
        Ok(id.into())
    }

    fn destroy_blob(&self, id: u64) -> io::Result<()> {
        self.inner().blobs.remove(id as u32)
    }

    fn blob(&self, id: u64) -> io::Result<Vec<u8>> {
        let inner = self.inner();
        let blob = inner.blobs.all.get(&(id as u32));
        blob.cloned().ok_or_else(|| Errno::NOENT.into())
    }

    fn add_framebuffer(&self, buffer: &Dmabuf, opaque: bool) -> io::Result<framebuffer::Handle> {
        let mut inner = self.inner();
        inner.calls.framebuffers += 1;
        inner.last_id += 1;
        let id = inner.last_id;
        let mut read_as = buffer.format();
        if opaque {
            read_as.code = format::without_alpha(read_as.code).unwrap_or(read_as.code);
        }
        inner.is_there()?;
        if !inner
            .objects
            .planes
            .iter()
            .any(|p| p.0.formats.contains(&read_as))
        {
            return Err(INVALID.into());
        }
        let size = buffer.size();
        inner.framebuffers.add(
            id,
            Buffer {
                size,
                format: read_as,
            },
        );
        Ok(object(id))
    }

    fn remove_framebuffer(&self, id: framebuffer::Handle) -> io::Result<()> {
        let id = u32::from(id);
        let mut inner = self.inner();
        inner.framebuffers.remove(id)?;
        for (_, all) in &mut inner.objects.planes {
            if value(all, "FB_ID") == u64::from(id) {
                for property in all {
                    if ["FB_ID", "CRTC_ID"].contains(&property.name.as_str()) {
                        property.value = 0;
                    }
                }
            }
        }
        Ok(())
    }

    fn framebuffers(&self) -> io::Result<Vec<framebuffer::Handle>> {
        let inner = self.inner();
        inner.is_there()?;
        Ok(inner
            .framebuffers
            .live
            .iter()
            .map(|id| object(*id))
            .collect())
    }

    fn close_framebuffer(&self, id: framebuffer::Handle) -> io::Result<()> {
        let mut inner = self.inner();
        if !inner.closes {
            return Err(INVALID.into());
        }
        inner.framebuffers.remove(id.into())
    }

    fn commit(&self, request: &Request, flags: Flags, number: u64) -> io::Result<()> {
        Ok(self.inner().commit(request, flags, number)?)
    }

    /// The kernel does not say here that the card is gone.
    fn flips(&self, out: &mut Vec<Flip>) -> io::Result<()> {
        let mut inner = self.inner();
        out.append(&mut inner.events);
        // It has nothing to read where there was none.
        let _ = rustix::io::read(&inner.news, &mut [0; 8]);
        Ok(())
    }

    fn news(&self) -> io::Result<OwnedFd> {
        self.inner().news.as_fd().try_clone_to_owned()
    }
}
