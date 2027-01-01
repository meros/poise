//! Makes the screens of a graphics card show a given state.
//!
//! Nothing here knows an app, a scene or who draws, or when it is time to: it is told an
//! [`OutputState`] for a screen, and answers how that went.
//!
//! - `state`: what a screen shows, as a value
//! - `plan`: from what is shown and what is to be shown to the kernel's request; pure
//! - `card`: what the screens show, what is on its way, and the framebuffers
//! - `ports`: the monitors that are plugged in, and what the card says of itself
//! - `kernel`: what is asked of the kernel. `drm_card` asks a real card, and `fake`, behind the
//!   feature of that name, is a card for tests. `pretend` puts HDR and refusals in front of
//!   a real card, for tests
//! - `showing`: shows finished pictures on one screen and keeps their buffers as long as it reads them.
//!   It asks through `screen`, which answers what a refusal means the same for every frame, and
//!   `in_flight` has the frame that is shown and the one on its way

mod card;
#[cfg(test)]
mod desk;
mod drm_card;
#[cfg(any(test, feature = "fake"))]
pub mod fake;
pub mod in_flight;
mod kernel;
mod plan;
mod ports;
pub mod pretend;
mod properties;
mod request;
pub mod screen;
pub mod showing;
mod state;
#[cfg(test)]
mod testing;

pub use card::{Card, CommitId, End, Left, Outcome};
pub use drm_card::DrmCard;
pub use kernel::{Flip, Kernel};
pub use plan::{Refusal, Update, Wanted, Way};
pub use ports::{About, Port};
pub use properties::{Kind, Objects, Plane, Property};
pub use request::Request;
pub use state::{
    Crop, Framebuffer, Gamma, GammaStep, HdrMetadata, Layer, Lit, OutputState, Place, Signal,
    SignalColors,
};
