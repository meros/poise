//! Process-wide work counters, read in-process by the
//! baseline benchmark (`crates/poise-bench/benches/baseline/`). They do not influence anything.

use std::sync::atomic::AtomicU64;

/// Frames drawn, on any output and backend.
pub static FRAMES: AtomicU64 = AtomicU64::new(0);
/// The longest frame of the headless backend, in microseconds: from its start until the GPU has drawn
/// it. Whoever measures sets it back to 0.
pub static LONGEST_FRAME_US: AtomicU64 = AtomicU64::new(0);
/// Scene rebuilds: passes in which the look drew the desktop into the scene anew
/// (`SceneReconciler::reconcile`). Since step 7a, `PoiseState::sync_scene` calls that only when
/// something it reads changed, so a call that changes nothing does not count.
pub static SCENE_SYNCS: AtomicU64 = AtomicU64::new(0);
/// Key events the shell got (`Event::Key`). None while the session is locked.
pub static SHELL_KEYS: AtomicU64 = AtomicU64::new(0);
/// Pointer motions the shell got while it holds the pointer: one a frame at most, however often
/// the mouse reports.
pub static HELD_MOTIONS: AtomicU64 = AtomicU64::new(0);
/// Paint orders that the scene patched where nodes changed instead of walking the whole scene
/// (`SceneGraph::paint_order_patches`): a drag step is one. The count of the scene drawn last.
pub static PAINT_PATCHES: AtomicU64 = AtomicU64::new(0);
/// Paint orders made, anew or by a patch (`SceneGraph::paint_order_cache_rebuilds`): one for a new
/// picture of a client. The count of the scene drawn last.
pub static PAINT_ORDERS: AtomicU64 = AtomicU64::new(0);
/// Render graphs patched where the paint order changed instead of compiled
/// (`poise_render::KeptGraph`): a drag step is one. Counted by the headless backend.
pub static GRAPH_PATCHES: AtomicU64 = AtomicU64::new(0);
