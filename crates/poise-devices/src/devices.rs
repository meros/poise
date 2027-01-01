//! The input devices, and whether the session has them.
//!
//! [`Devices`] is the one place that knows whether the session is here. It hears of it from the seat,
//! and it notices by itself when nobody says so: at a console switch logind revokes the devices at
//! once, and says that the session is away only when it gets to look which console is in front. If that
//! is ours again by then, it says nothing. What is left is a dead descriptor, which stays dead however
//! late somebody looks ([`Opener`]).
//!
//! So these hold, in whatever order things happen:
//!
//! - [`News::Away`] and [`News::Back`] take turns, and between them only devices go.
//! - The seat gets its answer to a pause once whoever took [`News::Away`] asks for more, which is when
//!   it has stopped using the devices.
//! - While the session is here, each device that is plugged in is open and alive, or is tried again.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::os::fd::BorrowedFd;
use std::rc::Rc;
use std::time::{Duration, Instant};

use poise_types::input::{DeviceId, DeviceSettings, Input, InputEvent};
use tracing::{debug, warn};

use crate::opener::{Loss, Opener};
use crate::session::{SharedSession, Signal};

/// The first look for a lost device: the word that the session is away comes before this in an
/// ordinary switch, and the kernel has taken an unplugged one out of `/sys`.
const FIRST_LOOK: Duration = Duration::from_millis(100);
const SLOWEST_LOOK: Duration = Duration::from_millis(1600);
/// How long a device that the seat does not open is tried again. Some never open.
const REFUSED_FOR: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq)]
pub enum News {
    /// What a device did. One that comes needs [`Devices::set`].
    Input(InputEvent),
    /// Another session has the seat. Stop using the cards before you ask for more.
    Away,
    /// The session is here again. Another one may have changed the screens.
    Back,
}

/// The lights of the keyboards.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Lights {
    pub num_lock: bool,
    pub caps_lock: bool,
    pub scroll_lock: bool,
}

/// Turns what the devices say into events. All of them are open, or none.
///
/// It opens and closes them through the [`Opener`] that it was made with.
pub trait Reader {
    /// Reads what there is, and waits for nothing.
    fn dispatch(&mut self);

    /// The next event of what was read.
    fn next(&mut self) -> Option<InputEvent>;

    /// Closes all devices. [`Self::next`] says of each that it went.
    fn close_all(&mut self);

    /// Opens all devices that are plugged in. False when it could not look which there are.
    fn open_all(&mut self) -> bool;

    /// Gives a device its settings. What is not set goes back to what the device starts with. Returns
    /// what it has then.
    fn set(&mut self, device: DeviceId, settings: &DeviceSettings) -> Option<DeviceSettings>;

    /// Also for keyboards that come later.
    fn set_lights(&mut self, lights: Lights);
}

/// For a session that reads no devices.
#[derive(Debug)]
pub struct NoReader;

impl Reader for NoReader {
    fn dispatch(&mut self) {}

    fn next(&mut self) -> Option<InputEvent> {
        None
    }

    fn close_all(&mut self) {}

    fn open_all(&mut self) -> bool {
        true
    }

    fn set(&mut self, _: DeviceId, _: &DeviceSettings) -> Option<DeviceSettings> {
        None
    }

    fn set_lights(&mut self, _: Lights) {}
}

/// When to look again for what is lost.
#[derive(Debug, Clone, Copy)]
struct Look {
    at: Instant,
    wait: Duration,
    since: Instant,
}

pub struct Devices {
    session: SharedSession,
    opener: Rc<RefCell<Opener>>,
    reader: Box<dyn Reader>,
    here: bool,
    /// What the last [`News`] said of it.
    told_here: bool,
    /// The devices that were told of.
    ids: Vec<DeviceId>,
    /// The seat waits to hear that the devices are not in use.
    owes_answer: bool,
    /// The source of the devices has something to read.
    readable: bool,
    look: Option<Look>,
    /// The reader could not say which devices there are.
    blind: bool,
    /// [`News::Back`] comes before the devices that were opened for it.
    next: VecDeque<News>,
    pretended: VecDeque<Signal>,
}

impl Devices {
    /// The session is here.
    pub fn new(
        session: SharedSession,
        opener: Rc<RefCell<Opener>>,
        reader: Box<dyn Reader>,
    ) -> Self {
        Self {
            session,
            opener,
            reader,
            here: true,
            told_here: true,
            ids: Vec::new(),
            owes_answer: false,
            readable: true,
            look: None,
            blind: false,
            next: VecDeque::new(),
            pretended: VecDeque::new(),
        }
    }

    /// Whether the session has the seat, as of the last [`News`].
    #[must_use]
    pub const fn is_here(&self) -> bool {
        self.told_here
    }

    /// The devices that are there.
    #[must_use]
    pub fn ids(&self) -> &[DeviceId] {
        &self.ids
    }

    /// There is something to read from the devices.
    pub const fn readable(&mut self) {
        self.readable = true;
    }

    /// For tests: acts as if the seat had said this.
    pub fn pretend(&mut self, signal: Signal) {
        self.pretended.push_back(signal);
    }

    pub fn set(&mut self, device: DeviceId, settings: &DeviceSettings) -> Option<DeviceSettings> {
        self.reader.set(device, settings)
    }

    pub fn set_lights(&mut self, lights: Lights) {
        self.reader.set_lights(lights);
    }

    /// What happened, one at a time until there is none. `cards`: those that are open. They are given
    /// to the next session before [`News::Away`] is told, and taken before [`News::Back`] is.
    pub fn next<'a>(
        &mut self,
        now: Instant,
        cards: impl Iterator<Item = BorrowedFd<'a>> + Clone,
    ) -> Option<News> {
        if std::mem::take(&mut self.owes_answer) {
            self.session.borrow_mut().let_go();
        }
        loop {
            if let Some(news) = self.next.pop_front() {
                self.told_here = news == News::Back;
                self.hand_over(cards);
                return Some(news);
            }
            if let Some(event) = self.reader.next() {
                match event.input {
                    Input::Added(_) => self.ids.push(event.device),
                    Input::Removed => self.ids.retain(|id| *id != event.device),
                    _ => {}
                }
                return Some(News::Input(event));
            }
            let signal = self.pretended.pop_front();
            let signal = signal.or_else(|| self.session.borrow_mut().take_signal());
            if let Some(signal) = signal {
                self.hear(signal);
                continue;
            }
            if std::mem::take(&mut self.readable) {
                self.reader.dispatch();
                continue;
            }
            if self.look(now, &cards) {
                continue;
            }
            return None;
        }
    }

    /// When [`Self::next`] has something to do although nothing came.
    #[must_use]
    pub fn wake_in(&self, now: Instant) -> Option<Duration> {
        self.look.map(|look| look.at.saturating_duration_since(now))
    }

    fn hear(&mut self, signal: Signal) {
        match signal {
            Signal::Pause => {
                self.owes_answer = true;
                if self.here {
                    self.leave();
                } else {
                    // Nobody has to stop using anything.
                    self.owes_answer = false;
                    self.session.borrow_mut().let_go();
                }
            }
            Signal::Activate => {
                if self.here {
                    // The word that it went away is missing.
                    self.leave();
                }
                self.come_back();
            }
        }
    }

    /// Gives the cards to the next session, or takes them.
    fn hand_over<'a>(&self, cards: impl Iterator<Item = BorrowedFd<'a>>) {
        let mut session = self.session.borrow_mut();
        for card in cards {
            if !self.told_here {
                // Refused when the seat has done so itself.
                if let Err(err) = session.give_card(card) {
                    debug!("the seat gives the card away itself: {err}");
                }
            } else if let Err(err) = session.take_card(card)
                && !session.has_card(card)
            {
                // Not tried again: the seat gives it back once, and does not say when that fails. The
                // kernel refuses Poise (EACCES); only opening the card anew could help.
                warn!("the card does not take what is shown: {err}");
            }
        }
    }

    fn leave(&mut self) {
        self.here = false;
        self.look = None;
        self.blind = false;
        self.opener.borrow_mut().set_here(false);
        self.reader.close_all();
        self.next.push_back(News::Away);
    }

    fn come_back(&mut self) {
        self.here = true;
        self.next.push_back(News::Back);
        self.open_all();
    }

    fn open_all(&mut self) {
        self.opener.borrow_mut().set_here(true);
        self.blind = !self.reader.open_all();
        // Not every reader wakes the loop for the devices that it has just opened.
        self.readable = true;
    }

    /// Looks for devices that were lost although the session is here, when it is time to. True when it
    /// did something about them.
    fn look<'a>(
        &mut self,
        now: Instant,
        cards: &(impl Iterator<Item = BorrowedFd<'a>> + Clone),
    ) -> bool {
        if !self.here || !(self.blind || self.opener.borrow().has_lost()) {
            self.look = None;
            return false;
        }
        let look = self.look.get_or_insert(Look {
            at: now + FIRST_LOOK,
            wait: FIRST_LOOK,
            since: now,
        });
        if now < look.at {
            return false;
        }
        look.wait = (look.wait * 2).min(SLOWEST_LOOK);
        look.at = now + look.wait;
        let long = now - look.since > REFUSED_FOR;
        if self.blind {
            self.reopen();
            return true;
        }
        let Some((node, loss)) = self.opener.borrow_mut().lost() else {
            self.look = None;
            return false;
        };
        let device = node.display();
        if loss == Loss::Refused && long {
            warn!(%device, "the seat does not open it; it is not tried again");
            self.opener.borrow_mut().forget_lost(&node);
            return false;
        }
        // logind does one thing at a time: its answer comes after all of a switch that has begun. So
        // the cards are asked again after it.
        let session = &self.session;
        let ours = || cards.clone().all(|card| session.borrow().has_card(card));
        if !ours() || !self.opener.borrow_mut().gives(&node) || !ours() {
            debug!(%device, ?loss, "the session does not have it: away");
            return false;
        }
        // When that does not help, the next look is later.
        let look = self.look;
        match loss {
            Loss::Dead => {
                warn!(%device, "the session went away and came back, and nobody said so; opening the devices again");
                self.leave();
                self.come_back();
            }
            Loss::Refused => {
                debug!(%device, "opens now; opening the devices again");
                self.reopen();
            }
        }
        self.look = look;
        true
    }

    /// Only the input devices: the session did not go away.
    fn reopen(&mut self) {
        self.opener.borrow_mut().set_here(false);
        self.reader.close_all();
        self.open_all();
    }
}

#[cfg(test)]
#[path = "devices_tests.rs"]
mod tests;
