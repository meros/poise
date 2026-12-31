//! `poise-host` owns the connections of all apps and relays them to Poise. When Poise exits, crashes
//! or is replaced, the host creates the apps' objects again in the next Poise, and the apps stay open.
//!
//! See `docs/LIVE_SWITCH.md`. The host has no GPU code and few dependencies, because it must
//! not crash: the session ends with it.

pub mod app;
pub mod child_env;
pub mod cli;
pub mod control;
pub mod diagnose;
pub mod host;
pub mod ipc;
pub mod kms;
pub mod ledger;
pub mod logger;
pub mod read_ahead;
pub mod rules;
pub mod seat;
pub mod steady;
pub mod sys;
pub mod x11;

pub use poise_wire::{table, wire};
