//! What each pixel format holds, and sets of formats with their layouts.
//!
//! Made from Smithay's `backend/allocator/format.rs`,
//! © 2017 Victor Berger and Victoria Brekenfeld, MIT (`vendor/smithay/LICENSE.txt`).

use std::sync::Arc;

use indexmap::IndexSet;

use crate::{Format, Fourcc};

/// What a pixel of a format holds.
struct Pixel {
    alpha: bool,
    /// All bits, with those that hold nothing.
    bits: usize,
    /// The bits that hold something.
    depth: usize,
}

/// `alone`: formats without a partner. `pairs`: one with alpha, all of whose bits hold something, and
/// the one that is the same without it.
macro_rules! formats {
    (
        alone { $($one:ident: $alpha:literal $bits:literal $depth:literal,)* }
        pairs { $($with:ident $without:ident: $both:literal $rest:literal,)* }
    ) => {
        const fn pixel(fourcc: Fourcc) -> Option<Pixel> {
            let (alpha, bits, depth) = match fourcc {
                $(Fourcc::$one => ($alpha, $bits, $depth),)*
                $(Fourcc::$with => (true, $both, $both),)*
                $(Fourcc::$without => (false, $both, $rest),)*
                _ => return None,
            };
            Some(Pixel { alpha, bits, depth })
        }

        /// The format that differs from `fourcc` only in that its alpha bits hold nothing.
        #[must_use]
        pub const fn without_alpha(fourcc: Fourcc) -> Option<Fourcc> {
            match fourcc {
                $(Fourcc::$with => Some(Fourcc::$without),)*
                _ => None,
            }
        }

        /// The format that has alpha where `fourcc` has bits that hold nothing.
        #[must_use]
        pub const fn with_alpha(fourcc: Fourcc) -> Option<Fourcc> {
            match fourcc {
                $(Fourcc::$without => Some(Fourcc::$with),)*
                _ => None,
            }
        }
    };
}

formats! {
    alone {
        R8: false 8 8,
        R16: false 16 16,
        Rg88: false 16 16,
        Gr88: false 16 16,
        Rg1616: false 32 32,
        Gr1616: false 32 32,
        Rgb332: false 8 8,
        Bgr233: false 8 8,
        Rgb565: false 16 16,
        Bgr565: false 16 16,
        Rgb888: false 24 24,
        Bgr888: false 24 24,
        Axbxgxrx106106106106: true 64 40,
    }
    pairs {
        Argb4444 Xrgb4444: 16 12,
        Abgr4444 Xbgr4444: 16 12,
        Rgba4444 Rgbx4444: 16 12,
        Bgra4444 Bgrx4444: 16 12,
        Argb1555 Xrgb1555: 16 15,
        Abgr1555 Xbgr1555: 16 15,
        Rgba5551 Rgbx5551: 16 15,
        Bgra5551 Bgrx5551: 16 15,
        Argb8888 Xrgb8888: 32 24,
        Abgr8888 Xbgr8888: 32 24,
        Rgba8888 Rgbx8888: 32 24,
        Bgra8888 Bgrx8888: 32 24,
        Argb2101010 Xrgb2101010: 32 30,
        Abgr2101010 Xbgr2101010: 32 30,
        Rgba1010102 Rgbx1010102: 32 30,
        Bgra1010102 Bgrx1010102: 32 30,
        Argb16161616f Xrgb16161616f: 64 48,
        Abgr16161616f Xbgr16161616f: 64 48,
    }
}

/// Whether pixels of this format can be see-through. `false` for one that is not known here.
#[must_use]
pub const fn has_alpha(fourcc: Fourcc) -> bool {
    matches!(pixel(fourcc), Some(Pixel { alpha: true, .. }))
}

/// The bits of a pixel, with those that hold nothing. `None` for a format that is not known here.
#[must_use]
pub const fn bits_per_pixel(fourcc: Fourcc) -> Option<usize> {
    match pixel(fourcc) {
        Some(pixel) => Some(pixel.bits),
        None => None,
    }
}

/// The bits of a pixel that hold something. `None` for a format that is not known here.
#[must_use]
pub const fn depth(fourcc: Fourcc) -> Option<usize> {
    match pixel(fourcc) {
        Some(pixel) => Some(pixel.depth),
        None => None,
    }
}

/// Formats with their layouts, in the order they were given. A clone is cheap.
#[derive(Debug, Default, Clone)]
pub struct FormatSet(Arc<IndexSet<Format>>);

impl FormatSet {
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &Format> {
        self.0.iter()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[must_use]
    pub fn contains(&self, format: &Format) -> bool {
        self.0.contains(format)
    }

    /// What both have, in the order of `self`.
    #[must_use]
    pub fn intersection(&self, other: &Self) -> Self {
        self.0.intersection(&other.0).copied().collect()
    }
}

impl FromIterator<Format> for FormatSet {
    fn from_iter<T: IntoIterator<Item = Format>>(iter: T) -> Self {
        Self(Arc::new(iter.into_iter().collect()))
    }
}

impl IntoIterator for FormatSet {
    type Item = Format;
    type IntoIter = indexmap::set::IntoIter<Format>;

    fn into_iter(self) -> Self::IntoIter {
        Arc::unwrap_or_clone(self.0).into_iter()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::Modifier;

    #[test]
    fn what_a_pixel_holds() {
        let of = |f| (has_alpha(f), bits_per_pixel(f), depth(f));
        assert_eq!(of(Fourcc::Argb8888), (true, Some(32), Some(32)));
        assert_eq!(of(Fourcc::Xrgb8888), (false, Some(32), Some(24)));
        assert_eq!(of(Fourcc::Xbgr2101010), (false, Some(32), Some(30)));
        assert_eq!(of(Fourcc::Nv12), (false, None, None));
    }

    #[test]
    fn partners_with_and_without_alpha() {
        assert_eq!(without_alpha(Fourcc::Abgr8888), Some(Fourcc::Xbgr8888));
        assert_eq!(with_alpha(Fourcc::Xbgr8888), Some(Fourcc::Abgr8888));
        assert_eq!(without_alpha(Fourcc::Xbgr8888), None);
        assert_eq!(with_alpha(Fourcc::Rgb565), None);
    }

    /// Few of each, so that two sets have something in common.
    pub fn some_formats() -> impl Strategy<Value = Vec<Format>> {
        let code = prop::sample::select(vec![
            Fourcc::Xrgb8888,
            Fourcc::Argb8888,
            Fourcc::Xrgb2101010,
            Fourcc::Nv12,
        ]);
        let modifier = prop::sample::select(vec![
            Modifier::Invalid,
            Modifier::Linear,
            Modifier::I915_x_tiled,
            Modifier::I915_y_tiled_gen12_rc_ccs,
        ]);
        let format = (code, modifier).prop_map(|(code, modifier)| Format { code, modifier });
        prop::collection::vec(format, 0..12)
    }

    proptest! {
        #[test]
        fn an_intersection_has_what_both_have(a in some_formats(), b in some_formats()) {
            let [first, second] = [&a, &b].map(|f| f.iter().copied().collect::<FormatSet>());
            let both = first.intersection(&second);
            for format in a.iter().chain(&b) {
                prop_assert_eq!(both.contains(format), a.contains(format) && b.contains(format));
            }
            let in_order: Vec<_> = first.iter().filter(|f| b.contains(f)).copied().collect();
            prop_assert_eq!(both.into_iter().collect::<Vec<_>>(), in_order);
        }
    }
}
