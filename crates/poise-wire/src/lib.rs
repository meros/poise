//! The Wayland wire format, and tables that describe protocols. With both a program can speak any
//! protocol by name: `poise-host` relays them, and `fussy` tests them.

#[cfg(feature = "describe")]
pub mod describe;
pub mod table;
pub mod wire;
