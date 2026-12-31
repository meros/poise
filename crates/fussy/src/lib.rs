//! `fussy` acts as the apps that are hard to please: a game that holds the pointer, a menu in a menu,
//! a notification with buttons. Each case does one such thing and says what came back.
//!
//! The cases run by hand in a window ([`ui`]), by command (`main.rs`), and as tests of Poise
//! (`poise-harness/tests/fussy_cases.rs`). How to add one: `docs/internals/FUSSY.md`.

pub mod bus;
pub mod case;
pub mod cases;
pub mod client;
pub mod compare;
pub mod guard;
pub mod hands;
pub mod keymap;
pub mod look;
pub mod offers;
pub mod paint;
pub mod private_bus;
pub mod private_session;
pub mod protocols;
pub mod record;
pub mod run;
pub mod stage;
pub mod transfer;
pub mod ui;
