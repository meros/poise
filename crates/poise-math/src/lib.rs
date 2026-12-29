//! Pure geometry, transforms, critically damped springs, Oklab/Oklch colors, and SDF primitives.
//!
//! Zero OS, Wayland, or GPU dependencies.

pub mod color;
pub mod color_management;
pub mod geom;
pub mod mat4;
pub mod motion;
pub mod sdf;
pub mod spring;
pub mod yuv;

pub use color::{LinearRgba, Oklab, Oklch, Srgba, fill_over};
pub use color_management::{
    CEA861_CHROMATICITY_SCALE, Chromaticity, ColorDescription, ColorPrimaries, ContentLightLevel,
    LuminanceRange, MasteringDisplayMetadata, Mat3, NamedPrimaries, OutputColorTransform,
    PrimariesSpec, RenderingIntent, SDR_DISPLAY_GAMMA, SdrPlaneEncoder, SurfaceColorTransform,
    TransferFunction, WP_CHROMATICITY_SCALE, WP_MIN_LUMINANCE_SCALE, bradford_adaptation_matrix,
    gamut_conversion_matrix, hlg_oetf, hlg_oetf_inv, nits_to_pq, pq_eotf, pq_oetf, pq_to_nits,
    sdr_display_light, sdr_display_light_inverse, srgb_eotf_extended, srgb_oetf_extended,
    tonemap_bt2408_rgb, tonemap_bt2408_scalar, transform_pixel,
};
pub use geom::{Point, Rect, Size, whole_pixel};
pub use mat4::{Affine2D, Mat4};
pub use motion::Motion;
pub use sdf::Squircle;
pub use spring::{
    DEFAULT_RUBBER_BAND_RESISTANCE, EPSILON_ANGLE, EPSILON_NORMALIZED, EPSILON_PIXELS, Spring,
    SpringConfig, SpringUnit, rubber_band, rubber_band_clamp,
};
pub use yuv::{YuvCoding, YuvMatrix, YuvRange, is_yuv_format};
