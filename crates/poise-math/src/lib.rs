//! Pure geometry, transforms, critically damped springs, Oklab/Oklch colors, and SDF primitives.
//!
//! Zero OS, Wayland, or GPU dependencies.

pub mod color;
pub mod geom;
pub mod mat4;
pub mod sdf;
pub mod spring;

pub use color::{LinearRgba, Oklab, Oklch, Srgba};
pub use geom::{Point, Rect, Size};
pub use mat4::Mat4;
pub use sdf::Squircle;
pub use spring::{Spring, SpringConfig, SpringRect};
