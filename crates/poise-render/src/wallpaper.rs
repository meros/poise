//! The picture behind all windows, from the file to the pixels a renderer uploads.

use poise_types::Wallpaper;
use tracing::warn;

/// A wallpaper picture's own size and the size it was uploaded at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WallpaperSize {
    native: (u32, u32),
    uploaded: (u32, u32),
}

/// RGBA pixels to upload.
pub struct WallpaperPixels {
    pub pixels: Vec<u8>,
    pub size: (u32, u32),
}

/// Knows which wallpaper a renderer has, and loads another when it is due.
#[derive(Debug, Default)]
pub struct WallpaperSource {
    shown: Option<Wallpaper>,
    size: Option<WallpaperSize>,
}

impl WallpaperSource {
    /// `None` while the renderer has what it needs. Else it drops what it has, and uploads what is
    /// in the answer, if anything.
    pub fn update(
        &mut self,
        wanted: Option<&Wallpaper>,
        outputs: impl Iterator<Item = (u32, u32)> + Clone,
    ) -> Option<Option<WallpaperPixels>> {
        if self.shown.as_ref() == wanted {
            // The same picture: only an output larger than it was sized for loads it again.
            let size = self.size?;
            let need = wallpaper_upload_size(size.native, outputs.clone());
            if size.uploaded == size.native
                || (need.0 <= size.uploaded.0 && need.1 <= size.uploaded.1)
            {
                return None;
            }
        }
        self.shown = wanted.cloned();
        self.size = None;
        let (pixels, native, size) = match wanted {
            None => return Some(None),
            Some(Wallpaper::Color([r, g, b])) => (vec![*r, *g, *b, 255], (1, 1), (1, 1)),
            Some(Wallpaper::Image(path)) => match image::open(path) {
                Ok(img) => {
                    let native = (img.width(), img.height());
                    let size = wallpaper_upload_size(native, outputs);
                    let rgba = img.to_rgba8();
                    let rgba = if size == native {
                        rgba
                    } else {
                        // A tent whose reach grows with the reduction: every source pixel
                        // counts, like an area filter. In the encoded values, as GL's linear
                        // filter samples them today.
                        image::imageops::resize(
                            &rgba,
                            size.0,
                            size.1,
                            image::imageops::FilterType::Triangle,
                        )
                    };
                    (rgba.into_raw(), native, size)
                }
                Err(err) => {
                    warn!("failed to load wallpaper {}: {err}", path.display());
                    return Some(None);
                }
            },
        };
        self.size = Some(WallpaperSize {
            native,
            uploaded: size,
        });
        Some(Some(WallpaperPixels { pixels, size }))
    }
}

/// The size to upload a wallpaper picture of `native` pixels at, so that it fills each of
/// `outputs` (their drawn sizes in pixels) by aspect-fill, as the wallpaper is drawn, with no
/// output sampling it finer than 1:1. The largest need wins; a picture is never enlarged, and
/// with no outputs it keeps its size.
#[must_use]
pub fn wallpaper_upload_size(
    native: (u32, u32),
    outputs: impl Iterator<Item = (u32, u32)>,
) -> (u32, u32) {
    let (w, h) = (native.0.max(1) as f64, native.1.max(1) as f64);
    let scale = outputs
        .map(|(ow, oh)| (f64::from(ow) / w).max(f64::from(oh) / h))
        .fold(None, |most: Option<f64>, s| {
            Some(most.map_or(s, |m| m.max(s)))
        });
    match scale {
        Some(s) if s < 1.0 => (
            ((w * s).ceil() as u32).clamp(1, native.0.max(1)),
            ((h * s).ceil() as u32).clamp(1, native.1.max(1)),
        ),
        _ => native,
    }
}

#[cfg(test)]
mod tests {
    use super::wallpaper_upload_size;

    #[test]
    fn a_wallpaper_is_uploaded_as_large_as_its_largest_cover_needs() {
        let outputs = [(2880, 1800), (3840, 2160)];
        // 6240x4160 covering 3840x2160 is scaled by 3840 / 6240: wide enough, and taller.
        assert_eq!(
            wallpaper_upload_size((6240, 4160), outputs.into_iter()),
            (3840, 2560)
        );
        // Cover takes the larger of the two ratios: a tall picture is limited by the width.
        assert_eq!(
            wallpaper_upload_size((4000, 8000), [(2000, 1000)].into_iter()),
            (2000, 4000)
        );
    }

    #[test]
    fn a_wallpaper_is_never_enlarged_and_keeps_its_size_without_outputs() {
        assert_eq!(
            wallpaper_upload_size((3840, 2160), [(3840, 2160)].into_iter()),
            (3840, 2160)
        );
        assert_eq!(
            wallpaper_upload_size((1920, 1080), [(3840, 2160)].into_iter()),
            (1920, 1080)
        );
        assert_eq!(
            wallpaper_upload_size((6240, 4160), std::iter::empty()),
            (6240, 4160)
        );
    }
}
