//! Shapes as they come: for each its place, its size and its corners, and how soft its edge is, all
//! in 256ths (`wl_fixed`).
//!
//! Pure: names no Wayland type.

use poise_math::Rect;
use poise_types::{EffectShape, MAX_EFFECT_SHAPES};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Wrong {
    Invalid,
    TooMany,
}

/// The shapes in `bytes`. `soft`: each has a word for its edge.
pub(super) fn read(bytes: &[u8], soft: bool) -> Result<Vec<EffectShape>, Wrong> {
    let words = bytes.chunks_exact(4);
    let rest = words.remainder();
    let words: Vec<f32> = words
        .map(|w| i32::from_ne_bytes([w[0], w[1], w[2], w[3]]) as f32 / 256.0)
        .collect();
    let each = if soft { 9 } else { 8 };
    if !rest.is_empty() || words.len() % each != 0 {
        return Err(Wrong::Invalid);
    }
    if words.len() / each > MAX_EFFECT_SHAPES {
        return Err(Wrong::TooMany);
    }
    let shapes = words.chunks_exact(each).map(|shape| {
        let [x, y, w, h] = [0, 1, 2, 3].map(|i| shape[i]);
        let radii = [4, 5, 6, 7].map(|i| shape[i]);
        let feather = shape.get(8).copied().unwrap_or(0.0);
        if w <= 0.0 || h <= 0.0 || feather < 0.0 || radii.iter().any(|r| *r < 0.0) {
            return Err(Wrong::Invalid);
        }
        let most = w.min(h) * 0.5;
        Ok(EffectShape {
            rect: Rect::new(x, y, w, h),
            radii: radii.map(|r| r.min(most)),
            feather,
        })
    });
    shapes.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A shape of 200 x 40 with these corners and this edge.
    fn shape(radius: f32, feather: Option<f32>) -> Vec<f32> {
        let mut words = vec![10.5, 20.0, 200.0, 40.0, radius, radius, radius, radius];
        words.extend(feather);
        words
    }

    fn bytes(words: &[f32]) -> Vec<u8> {
        let fixed = words.iter().map(|w| (w * 256.0).round() as i32);
        fixed.flat_map(i32::to_ne_bytes).collect()
    }

    #[test]
    fn a_shape_is_read_as_it_was_said() {
        let rect = Rect::new(10.5, 20.0, 200.0, 40.0);
        let soft = read(&bytes(&shape(18.0, Some(6.25))), true).unwrap();
        let radii = [18.0; 4];
        let is = |feather| EffectShape {
            rect,
            radii,
            feather,
        };
        assert_eq!(soft, [is(6.25)]);
        let hard = read(&bytes(&shape(18.0, None)), false).unwrap();
        assert_eq!(hard, [is(0.0)]);
        assert_eq!(read(&[], true), Ok(vec![]));
    }

    #[test]
    fn corners_are_at_most_half_of_the_shorter_side() {
        let read = read(&bytes(&shape(99.0, None)), false).unwrap();
        assert_eq!(read[0].radii, [20.0; 4]);
    }

    #[test]
    fn sixteen_are_enough() {
        let many = |count| bytes(&shape(2.0, None).repeat(count));
        assert_eq!(read(&many(16), false).unwrap().len(), 16);
        assert_eq!(read(&many(17), false), Err(Wrong::TooMany));
    }

    #[test]
    fn what_makes_no_sense_is_refused() {
        let good = shape(2.0, Some(1.0));
        for (at, value) in [
            (2, 0.0),
            (2, -1.0),
            (3, 0.0),
            (4, -1.0),
            (7, -1.0),
            (8, -1.0),
        ] {
            let mut wrong = good.clone();
            wrong[at] = value;
            assert_eq!(read(&bytes(&wrong), true), Err(Wrong::Invalid), "{at}");
        }
        let cut = bytes(&good);
        for length in [1, 32, 35] {
            assert_eq!(read(&cut[..length], true), Err(Wrong::Invalid), "{length}");
        }
    }
}
