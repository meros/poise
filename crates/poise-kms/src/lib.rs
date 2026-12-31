//! Makes the screens of a graphics card show a given state.
//!
//! Nothing here knows an app, a scene or who draws, or when it is time to: it is told an
//! [`OutputState`] for a screen, and answers how that went.
//!
//! - [`state`]: what a screen shows, as a value
//! - [`plan`]: from what is shown and what is to be shown to the kernel's request; pure
#![expect(dead_code, reason = "what sends the request comes next")]

#[cfg(test)]
mod fake;
pub mod plan;
pub mod properties;
pub mod request;
pub mod state;
#[cfg(test)]
mod testing;
