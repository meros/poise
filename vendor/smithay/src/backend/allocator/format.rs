//! Pixel formats: `poise-buffer`'s, under the names that this copy has for them.

pub use poise_buffer::format::{
    bits_per_pixel as get_bpp, depth as get_depth, has_alpha, with_alpha as get_transparent,
    without_alpha as get_opaque, FormatSet,
};
