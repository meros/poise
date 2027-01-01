//! What the i3 shell and its looks draw, as pictures and as text. The renderer's own tests, which know no
//! shell and no look, are in `crates/poise-render/tests/`.

mod beside_windows;
mod golden_frames;
mod gpu_passes;
#[path = "../../../poise-render/tests/support/mirror.rs"]
mod mirror;
mod paint_text;
mod rig;
