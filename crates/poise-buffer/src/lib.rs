//! Pixels in the memory of a graphics card: which formats there are, and which of them a screen's
//! buffers get. Nothing here knows a screen, an app or who draws.
//!
//! - [`format`]: what a format holds, and sets of formats
//! - [`layouts`]: the format of a screen's buffers, and the layouts it is tried with
//!
//! Parts are made from [Smithay](https://github.com/Smithay/smithay)'s code; those files say so.

pub mod format;
pub mod layouts;

pub use drm_fourcc::{DrmFormat as Format, DrmFourcc as Fourcc, DrmModifier as Modifier};
pub use format::FormatSet;
pub use layouts::Layouts;
