//! The session, and the devices that it gives out: keyboards, mice, touchpads, touchscreens, pens and
//! switches as plain events, and the graphics cards.
//!
//! - [`session`]: who has the seat and the screens, and how a device file is opened
//! - [`devices`]: whether the session is here, and what its input devices say. The one place that
//!   knows what a console switch does to them
//! - [`opener`]: every open and close of an input device, and which were lost
//! - [`libinput`]: from libinput to events
//! - [`cards`]: the graphics cards, as udev has them
//! - [`recording`]: events in a file, and back

pub mod cards;
pub mod devices;
pub mod libinput;
mod master;
pub mod opener;
pub mod recording;
pub mod session;

pub use devices::{Devices, Lights, News, Reader};
pub use opener::Opener;
pub use session::{LibSeat, Session, SharedSession, Signal};
