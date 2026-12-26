//! The colours that glass splits light into: the same for all its pixels, so not for the shader to
//! work out.

use poise_types::LayerEffects;

/// Size of `u_spectrum` in the glass shader.
const MAX_TAPS: usize = 16;

/// Colours that leave the glass this close together, in pixels, take one tap: of a blurred picture
/// that shows the same.
pub const ONE_TAP_SPREAD: f32 = 0.25;

/// How many taps the glass shader takes, and for each its share of red, green and blue and the
/// inverse of the glass's index of refraction there.
pub fn spectral_taps(material: &LayerEffects) -> (usize, [[f32; 4]; MAX_TAPS]) {
    let count = (material.samples as usize).clamp(1, MAX_TAPS);
    let mut taps = [[0.0; 4]; MAX_TAPS];
    let mut sum = [0.0; 3];
    for (i, tap) in taps.iter_mut().take(count).enumerate() {
        let along = if count == 1 {
            0.5
        } else {
            i as f32 / (count - 1) as f32
        };
        let nm = 400.0 + 300.0 * along;
        let um = nm * 0.001;
        // Cauchy's law, around the sodium line.
        let bend = 1.0 / (um * um) - 1.0 / (0.5893 * 0.5893);
        let index = (material.refraction + material.dispersion * bend).max(1.0001);
        let [r, g, b] = if count == 1 { [1.0; 3] } else { weight(nm) };
        *tap = [r, g, b, 1.0 / index];
        for (sum, w) in sum.iter_mut().zip([r, g, b]) {
            *sum += w;
        }
    }
    for tap in &mut taps[..count] {
        for (w, sum) in tap.iter_mut().zip(sum) {
            *w /= f32::max(sum, 0.0001);
        }
    }
    (count, taps)
}

/// The linear sRGB of light of `nm` nanometres, from a fit of the CIE 1931 colour matching functions
/// (Wyman, Sloan and Shirley, 2013).
fn weight(nm: f32) -> [f32; 3] {
    let lobe = |middle: f32, below: f32, above: f32| {
        let t = (nm - middle) / if nm < middle { below } else { above };
        (-0.5 * t * t).exp()
    };
    let x = lobe(442.0, 22.4, 34.0) * 0.362 + lobe(599.8, 37.9, 31.0) * 1.056
        - lobe(501.1, 20.4, 26.2) * 0.065;
    let y = lobe(568.8, 46.9, 40.5) * 0.821 + lobe(530.9, 16.3, 31.1) * 0.286;
    let z = lobe(437.0, 11.8, 36.0) * 1.217 + lobe(459.0, 26.0, 13.8) * 0.681;
    [
        3.2406 * x - 1.5372 * y - 0.4986 * z,
        -0.9689 * x + 1.8758 * y + 0.0415 * z,
        0.0557 * x - 0.2040 * y + 1.0570 * z,
    ]
    .map(|c| c.max(0.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn white_stays_white_and_blue_bends_most() {
        for samples in [0.0, 1.0, 8.0, 16.0, 40.0] {
            let material = LayerEffects {
                samples,
                refraction: 1.56,
                dispersion: 0.012,
                ..LayerEffects::default()
            };
            let (count, taps) = spectral_taps(&material);
            assert_eq!(count, (samples as usize).clamp(1, MAX_TAPS));
            for c in 0..3 {
                let sum: f32 = taps[..count].iter().map(|t| t[c]).sum();
                assert!((sum - 1.0).abs() < 1e-5, "{samples} taps: {sum}");
            }
            assert!(taps[..count].windows(2).all(|t| t[0][3] < t[1][3]));
        }
    }
}
