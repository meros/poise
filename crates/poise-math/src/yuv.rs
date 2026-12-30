//! How the colours of a video buffer are coded: the matrix between RGB and YUV, and the range of the
//! numbers.

use serde::{Deserialize, Serialize};

/// The matrix, by the standard that has it. The colour is stored as differences to the brightness,
/// and the standards weigh red, green and blue in the brightness differently.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum YuvMatrix {
    #[serde(rename = "bt601")]
    Bt601,
    #[default]
    #[serde(rename = "bt709")]
    Bt709,
    /// The one with non-constant luminance.
    #[serde(rename = "bt2020")]
    Bt2020,
}

impl YuvMatrix {
    pub const ALL: [Self; 3] = [Self::Bt601, Self::Bt709, Self::Bt2020];

    /// The parts of red and blue in the brightness. Green has the rest.
    const fn weights(self) -> (f32, f32) {
        match self {
            Self::Bt601 => (0.299, 0.114),
            Self::Bt709 => (0.2126, 0.0722),
            Self::Bt2020 => (0.2627, 0.0593),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum YuvRange {
    /// Of 0 to 255, black is 16 and white 235, and the colour goes from 16 to 240. Also called limited.
    #[default]
    Narrow,
    Full,
}

impl YuvRange {
    pub const ALL: [Self; 2] = [Self::Narrow, Self::Full];
}

/// The default is what a buffer has whose app says nothing: BT.709 in narrow range, as nearly all
/// video is, and as mutter and Weston have it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct YuvCoding {
    pub matrix: YuvMatrix,
    pub range: YuvRange,
}

impl YuvCoding {
    #[must_use]
    pub const fn new(matrix: YuvMatrix, range: YuvRange) -> Self {
        Self { matrix, range }
    }

    /// Four columns: times `(y, cb, cr, 1)`, as a texture gives them from 0 to 1, that is
    /// `(r, g, b, 1)`. Ten bits have the same offsets as eight, so that this is what Mesa does
    /// behind `samplerExternalOES`.
    #[must_use]
    pub fn to_rgb(self) -> [f32; 16] {
        let (red, blue) = self.matrix.weights();
        let green = 1.0 - red - blue;
        let (black, y, c) = match self.range {
            YuvRange::Narrow => (16.0 / 255.0, 255.0 / 219.0, 255.0 / 224.0),
            YuvRange::Full => (0.0, 1.0, 1.0),
        };
        let middle = 128.0 / 255.0;
        let cb = [
            0.0,
            -2.0 * blue * (1.0 - blue) / green * c,
            2.0 * (1.0 - blue) * c,
        ];
        let cr = [
            2.0 * (1.0 - red) * c,
            -2.0 * red * (1.0 - red) / green * c,
            0.0,
        ];
        let zero = |i: usize| -y * black - middle * (cb[i] + cr[i]);
        [
            y,
            y,
            y,
            0.0, //
            cb[0],
            cb[1],
            cb[2],
            0.0, //
            cr[0],
            cr[1],
            cr[2],
            0.0, //
            zero(0),
            zero(1),
            zero(2),
            1.0,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Codes of a pixel from 0 to 255, and what it is in RGB, as the standards' own tables have it.
    #[test]
    fn known_codes_have_known_colours() {
        use YuvMatrix::{Bt601, Bt709, Bt2020};
        use YuvRange::{Full, Narrow};
        let cases = [
            (Bt601, Narrow, [81, 90, 240], [255, 0, 0]),
            (Bt601, Narrow, [145, 54, 34], [0, 255, 0]),
            (Bt601, Narrow, [41, 240, 110], [0, 0, 255]),
            (Bt709, Narrow, [63, 102, 240], [255, 0, 0]),
            (Bt709, Narrow, [173, 42, 26], [0, 255, 0]),
            (Bt709, Narrow, [32, 240, 118], [0, 0, 255]),
            (Bt2020, Narrow, [74, 97, 240], [255, 0, 0]),
            (Bt2020, Narrow, [29, 240, 119], [0, 0, 255]),
            (Bt601, Full, [76, 85, 255], [254, 0, 0]),
            (Bt709, Full, [54, 99, 255], [254, 0, 0]),
            (Bt709, Full, [255, 128, 128], [255, 255, 255]),
            (Bt709, Narrow, [235, 128, 128], [255, 255, 255]),
            (Bt709, Narrow, [16, 128, 128], [0, 0, 0]),
        ];
        for (matrix, range, yuv, rgb) in cases {
            let m = YuvCoding::new(matrix, range).to_rgb();
            let v = [yuv[0], yuv[1], yuv[2], 255].map(|c| c as f32 / 255.0);
            for (i, want) in rgb.into_iter().enumerate() {
                let have: f32 = (0..4).map(|c| m[c * 4 + i] * v[c]).sum::<f32>() * 255.0;
                assert!(
                    (have - want as f32).abs() < 2.0,
                    "{matrix:?} {range:?} {yuv:?}: {have} for {want}"
                );
            }
        }
    }
}
