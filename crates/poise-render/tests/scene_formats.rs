#![cfg(feature = "gles")]
//! The format of the scene target.

use poise_render::gles::TargetFormat;

const FORMATS: [TargetFormat; 4] = [
    TargetFormat::Rgba16F,
    TargetFormat::Rgb10A2,
    TargetFormat::Srgb8A8,
    TargetFormat::Rgba8,
];

/// Content that needs half floats gets them whatever the SDR format is, and keeps them for
/// `FLOAT_HOLD` after it is gone; everything else uses the SDR format, on HDR outputs too.
#[test]
fn half_float_scene_targets_follow_the_content() {
    use poise_render::gles::{FLOAT_HOLD, scene_format_for};
    use std::time::{Duration, Instant};

    let t0 = Instant::now();
    let late = Duration::from_millis(1);
    for sdr in FORMATS {
        let float = TargetFormat::Rgba16F;
        assert_eq!(scene_format_for(false, None, t0, sdr), sdr);
        assert_eq!(scene_format_for(true, None, t0, sdr), float);
        let held = t0 + FLOAT_HOLD - late;
        assert_eq!(scene_format_for(false, Some(t0), held, sdr), float);
        let over = t0 + FLOAT_HOLD + late;
        assert_eq!(scene_format_for(false, Some(t0), over, sdr), sdr);
        assert_eq!(scene_format_for(true, Some(t0), over, sdr), float);
    }
}
