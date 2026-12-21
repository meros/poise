//! Process-wide work counters, written through [`crate::TelemetryBridge`] and read in-process by the
//! baseline benchmark (`crates/poise-harness/benches/baseline/`). They do not influence anything.

use std::sync::atomic::AtomicU64;

/// Frames drawn, on any output and backend.
pub static FRAMES: AtomicU64 = AtomicU64::new(0);
/// Full passes from WM state to scene (`PoiseState::sync_scene`).
pub static SCENE_SYNCS: AtomicU64 = AtomicU64::new(0);
