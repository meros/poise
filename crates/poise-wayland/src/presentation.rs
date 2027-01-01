//! `wp_presentation`: an app hears when a picture of its came on the screen. Video players and games
//! keep time with it.

use std::time::Duration;

use poise_types::{OutputId, SurfaceId};
use smithay::wayland::compositor::{Cacheable, with_states};
use wayland_server::{DataInit, DisplayHandle, Resource};

use crate::dispatch::{Call, Global, Host, Interface, Plain};
use crate::{ClientEvent, Clients};

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_protocols::wp::presentation_time::server::{
        wp_presentation::{self, WpPresentation},
        wp_presentation_feedback::{self, WpPresentationFeedback},
    };
}

/// `CLOCK_MONOTONIC`, as the kernel counts the clocks. It is the clock of [`Shown::at`].
const CLOCK: u32 = 1;

/// A frame that came on a screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shown {
    pub at: Duration,
    pub refresh: Refresh,
    /// The number of this refresh of the screen.
    pub count: u64,
    /// How a real screen took it. `None`: there is none, as in a window.
    pub flip: Option<Flip>,
}

/// When the next frame can come.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refresh {
    Unknown,
    Every(Duration),
    /// The screen waits for the frame, and this is the least.
    AfterAtLeast(Duration),
}

/// What is known of a frame on a real screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Flip {
    /// The time is the card's own.
    pub hw_clock: bool,
    /// The app's picture was shown as it is, and not drawn.
    pub direct: bool,
}

impl Shown {
    /// What the refresh is for an object of `version`. 0 says that it is not constant.
    fn refresh_ns(&self, version: u32) -> u32 {
        let time = match self.refresh {
            Refresh::Every(time) => time,
            Refresh::AfterAtLeast(time) if version >= 2 => time,
            Refresh::AfterAtLeast(_) | Refresh::Unknown => Duration::ZERO,
        };
        time.as_nanos().try_into().unwrap_or(u32::MAX)
    }

    fn kind(&self) -> wire::wp_presentation_feedback::Kind {
        use wire::wp_presentation_feedback::Kind;
        let Some(flip) = self.flip else {
            return Kind::Vsync;
        };
        let mut kind = Kind::Vsync | Kind::HwCompletion;
        kind.set(Kind::HwClock, flip.hw_clock);
        kind.set(Kind::ZeroCopy, flip.direct);
        kind
    }
}

/// Who wants to hear of the picture of one commit. The copy has those until #292.
#[derive(Debug, Default)]
struct Asked(Vec<wire::WpPresentationFeedback>);

impl Cacheable for Asked {
    fn commit(&mut self, _: &DisplayHandle) -> Self {
        Self(std::mem::take(&mut self.0))
    }

    /// A new picture replaces one that was never shown.
    fn merge_into(mut self, into: &mut Self, _: &DisplayHandle) {
        if !self.0.is_empty() {
            *into = Self(std::mem::take(&mut self.0));
        }
    }
}

/// Each object hears one of two things: shown, or this.
impl Drop for Asked {
    fn drop(&mut self) {
        for object in self.0.drain(..) {
            object.discarded();
        }
    }
}

/// How many wait to hear that a picture was shown. Every frame asks, and mostly nobody does.
#[derive(Debug, Default)]
pub(crate) struct Feedbacks(usize);

impl<H> Clients<H> {
    /// Whether an app waits to hear that the picture of `surface` was shown.
    #[must_use]
    pub fn waits_to_be_shown(&self, surface: SurfaceId) -> bool {
        if self.feedbacks.0 == 0 {
            return false;
        }
        let object = self.surfaces.object(surface);
        object.is_some_and(|s| {
            with_states(s, |states| {
                !states.cached_state.get::<Asked>().current().0.is_empty()
            })
        })
    }

    /// The picture of `surface` came on `screen`.
    pub fn shown(&self, surface: SurfaceId, screen: OutputId, shown: &Shown) {
        if self.feedbacks.0 == 0 {
            return;
        }
        let Some(surface) = self.surfaces.object(surface) else {
            return;
        };
        let objects = with_states(surface, |states| {
            std::mem::take(&mut states.cached_state.get::<Asked>().current().0)
        });
        let halves = |n: u64| ((n >> 32) as u32, n as u32);
        let (sec_hi, sec_lo) = halves(shown.at.as_secs());
        let (count_hi, count_lo) = halves(shown.count);
        for object in objects {
            if let Some(client) = surface.client() {
                for output in self.screens.objects_of(screen, &client) {
                    object.sync_output(output);
                }
            }
            object.presented(
                sec_hi,
                sec_lo,
                shown.at.subsec_nanos(),
                shown.refresh_ns(object.version()),
                count_hi,
                count_lo,
                shown.kind(),
            );
        }
    }
}

impl Global for wire::WpPresentation {
    const VERSION: u32 = 2;

    fn bound<H: Host>(_: &mut Clients<H>, object: &Self) {
        object.clock_id(CLOCK);
    }
}

impl Interface for wire::WpPresentation {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::wp_presentation::Request;
        if let Request::Feedback { surface, callback } = request {
            let object = H::init(new, callback, ());
            call.clients.feedbacks.0 += 1;
            with_states(&surface, |states| {
                states.cached_state.get::<Asked>().pending().0.push(object);
            });
        }
        None
    }
}

/// It has no requests, and ends with what it hears.
impl Interface for wire::WpPresentationFeedback {
    type Data = Plain;

    fn request<H: Host>(
        _: Call<'_, Self, H>,
        _: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        None
    }

    fn gone<H: Host>(clients: &mut Clients<H>, _: &Self, _: &Plain) -> Option<ClientEvent> {
        clients.feedbacks.0 -= 1;
        None
    }
}
