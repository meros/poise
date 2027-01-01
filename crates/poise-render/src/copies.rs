//! Small copies of what is drawn much smaller than it is: the windows in the
//! overview's pictures, and thumbnails. Drawn straight from its full picture, a small one
//! flickers and loses its text, as most of its pixels are never read.
//!
//! What is on the screen plays at its own pace, however small it is. So a window with a copy gets a
//! new one in the same frame as its new picture. Only windows that come into sight, all at once when
//! the overview or the row of recent windows opens, get theirs over a few frames, nearest first.
//! Until then a window is drawn from its full picture, which is just as new.
//!
//! Making the textures of a copy can cost more than drawing it: the kernel has to find and clear their
//! memory. So the frame before makes them, while the GPU draws it. Uploads take their time of a frame
//! too: apps that wake up as they come into sight often draw all at once ([`hold_back`]).

use poise_math::{
    ColorDescription, ColorPrimaries, Rect, RenderingIntent, SurfaceColorTransform,
    TransferFunction,
};
use poise_types::SurfaceId;

use crate::graph::{PassKind, RenderGraph};

/// Drawn smaller than this, a window is drawn from its copy. Down to half, the GPU's own filter
/// reads every pixel. A tile carried by its drag is a little larger, and needs none.
pub const COPY_BELOW: f32 = 0.5;

/// How many pixels of full pictures one frame may copy for windows that come into sight: one that
/// fills a laptop's screen of 2880x1800. It always makes one copy, however large. Beside the rest of
/// a frame there, two take longer than a refresh at 120 Hz has.
pub const PIXELS_PER_FRAME: u64 = 6_000_000;

/// The textures for the copy of a window with more pixels than this are made a frame ahead.
const MADE_AT_ONCE: u64 = 1_000_000;

/// A frame before which apps had more pixels than this uploaded has enough to do.
const UPLOADED: u64 = 2_000_000;

/// Whether the large windows that come into sight wait one frame more, as `uploaded` pixels of apps
/// that draw in shared memory went to the GPU for this one. Never twice in a row (`held`): an app
/// may draw all the time.
pub fn hold_back(uploaded: u64, held: &mut bool) -> bool {
    *held = uploaded > UPLOADED && !*held;
    *held
}

/// Which picture a copy was made from: the id of its buffer, and the commit.
pub type Picture = (u64, u64);

/// A copy that a frame wants to draw from.
#[derive(Debug, Clone, Copy)]
pub struct Wanted {
    /// One copy for each window, so that a new picture replaces the copy of the last.
    pub of: SurfaceId,
    pub picture: Picture,
    /// How many pixels the full picture has, across and down as it is stored: so is its copy.
    pub size: (u32, u32),
    pub opaque: bool,
    /// Where it is drawn.
    pub at: Rect,
}

impl Wanted {
    #[must_use]
    pub fn pixels(&self) -> u64 {
        u64::from(self.size.0) * u64::from(self.size.1)
    }
}

/// How a copy is decoded: as sRGB, to the scene's primaries.
#[must_use]
pub fn decoding(working: &ColorPrimaries) -> SurfaceColorTransform {
    SurfaceColorTransform::new(
        &ColorDescription::srgb(),
        working,
        RenderingIntent::Perceptual,
    )
}

/// Whether the copy of a client with the colours `color` blends as in sRGB. Its full picture does
/// too, so a translucent window does not get more see-through when it is drawn small.
#[must_use]
pub fn blends_in_srgb(
    srgb_blend: bool,
    color: &ColorDescription,
    opaque: bool,
    opacity: f32,
) -> bool {
    srgb_blend && color.transfer == TransferFunction::Srgb && (!opaque || opacity < 0.999)
}

/// The copies `graph` wants.
pub fn wanted(graph: &RenderGraph) -> Vec<Wanted> {
    let of_pass = |kind: &PassKind| match kind {
        PassKind::MipmapDownscale { source, buffer, at } => Some(Wanted {
            of: *source,
            picture: (buffer.id, buffer.generation),
            size: buffer.stored_size(),
            opaque: buffer.opaque,
            at: *at,
        }),
        _ => None,
    };
    graph
        .passes
        .iter()
        .filter_map(|p| of_pass(&p.kind))
        .collect()
}

/// What a frame does about the copies that are not of the present picture.
#[derive(Debug, Default)]
pub struct Chosen {
    pub make: Vec<Wanted>,
    /// Those for a later frame, the next ones first.
    pub wait: Vec<Wanted>,
}

/// Chooses from `missing`. A window whose copy `was_shown` in the last frame of the screen never
/// waits. The others go from the middle of `output` outwards, and a large one waits until it
/// `has_room`: the last frame made its textures, as [`Chosen::next`] told it.
pub fn choose(
    missing: Vec<Wanted>,
    output: Rect,
    was_shown: impl Fn(SurfaceId) -> bool,
    has_room: impl Fn(SurfaceId) -> bool,
) -> Chosen {
    let (mut make, mut first): (Vec<_>, Vec<_>) =
        missing.into_iter().partition(|w| was_shown(w.of));
    let middle = output.center();
    let away = |w: &Wanted| {
        let at = w.at.center();
        (at.x - middle.x).hypot(at.y - middle.y)
    };
    first.sort_by(|a, b| away(a).total_cmp(&away(b)));
    let (mut first, mut wait): (Vec<_>, Vec<_>) =
        (first.into_iter()).partition(|w| w.pixels() <= MADE_AT_ONCE || has_room(w.of));
    let mut later = first.split_off(that_fit(&first));
    later.append(&mut wait);
    let wait = later;
    make.append(&mut first);
    Chosen { make, wait }
}

/// How many of `first` one frame copies.
fn that_fit(first: &[Wanted]) -> usize {
    let mut pixels = 0;
    let fits = |w: &&Wanted| {
        let none_yet = pixels == 0;
        pixels += w.pixels();
        none_yet || pixels <= PIXELS_PER_FRAME
    };
    first.iter().take_while(fits).count()
}

/// The sizes of a copy of a picture of `size`, without those that its `last` copy has.
pub fn own_sizes(size: (u32, u32), last: Vec<(u32, u32)>) -> impl Iterator<Item = (u32, u32)> {
    let (first, more) = steps(size);
    let own = std::iter::once(first).chain(more.into_iter().map(|step| step.size));
    own.filter(move |size| !last.contains(size))
}

/// The sizes of the pictures between the steps of these copies, each once: one copy uses them after
/// the other.
#[must_use]
pub fn between_sizes(copies: &[Wanted]) -> Vec<(u32, u32)> {
    let mut sizes = Vec::new();
    for step in copies.iter().flat_map(|w| steps(w.size).1) {
        if !sizes.contains(&step.between) {
            sizes.push(step.between);
        }
    }
    sizes
}

impl Chosen {
    /// Whether this frame draws the window from its full picture.
    #[must_use]
    pub fn waits(&self, of: SurfaceId) -> bool {
        self.wait.iter().any(|w| w.of == of)
    }

    /// The copies that the next frame makes, if nothing changes. This frame makes their textures.
    #[must_use]
    pub fn next(&self) -> &[Wanted] {
        &self.wait[..that_fit(&self.wait)]
    }
}

/// The size of a step of a copy, and of the picture between it and the last one, which is halved
/// only across.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Step {
    pub size: (u32, u32),
    pub between: (u32, u32),
}

/// The size of a copy's first step, half of the full picture of `width` and `height`, and the smaller
/// steps after it.
#[must_use]
pub fn steps((width, height): (u32, u32)) -> ((u32, u32), Vec<Step>) {
    let half = |v: u32| (v / 2).max(1);
    let first = (half(width), half(height));
    let mut steps = Vec::new();
    let mut last = first;
    while (last.0 > 32 || last.1 > 32) && steps.len() < 5 {
        let size = (half(last.0), half(last.1));
        steps.push(Step {
            size,
            between: (size.0, last.1),
        });
        last = size;
    }
    (first, steps)
}

/// The places where the Lanczos-2 filter reads: `(offset, weight)` in source pixels, on both sides
/// of the middle.
pub const TAPS: usize = 6;

/// The filter that makes `to` pixels of `from`: the weight of the middle, and the other places it
/// reads. Those with a weight of 0 are last.
#[must_use]
pub fn lanczos2(from: u32, to: u32) -> (f32, [[f32; 4]; TAPS]) {
    use std::f32::consts::PI;
    let sinc = |x: f32| {
        if x < 1e-5 {
            1.0
        } else {
            (PI * x).sin() / (PI * x)
        }
    };
    let ratio = (from as f32 / to as f32).max(1.0);
    let weight = |offset: usize| {
        let x = offset as f32 / ratio;
        if x < 2.0 {
            sinc(x) * sinc(x * 0.5)
        } else {
            0.0
        }
    };
    let mut taps = [[0.0; 4]; TAPS];
    if from == 2 * to {
        // Each place is in the middle of two pixels. So what the GPU reads there is their mean, and
        // one read between the pixels does for two that have weights of the same sign.
        let of = |pixel: usize| (weight(pixel) + weight(pixel + 1)) * 0.5;
        for (tap, near) in taps.iter_mut().zip([0, 2]) {
            let (a, b) = (of(near), of(near + 1));
            *tap = [near as f32 + 0.5 + b / (a + b), a + b, 0.0, 0.0];
        }
        return (0.0, taps);
    }
    for (i, tap) in taps.iter_mut().enumerate() {
        *tap = [(i + 1) as f32, weight(i + 1), 0.0, 0.0];
    }
    (weight(0), taps)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn want(id: u64, x: f32, pixels: u64) -> Wanted {
        Wanted {
            of: SurfaceId(id),
            picture: (id, 1),
            size: (pixels as u32, 1),
            opaque: true,
            at: Rect::new(x - 10.0, 490.0, 20.0, 20.0),
        }
    }

    fn ids(list: &[Wanted]) -> Vec<u64> {
        list.iter().map(|w| w.of.0).collect()
    }

    const OUTPUT: Rect = Rect::new(0.0, 0.0, 1000.0, 1000.0);

    #[test]
    fn a_frame_makes_a_few_copies_from_the_middle_outwards() {
        let half = PIXELS_PER_FRAME / 2;
        let all = vec![
            want(1, 0.0, half),
            want(2, 480.0, half),
            want(3, 700.0, half),
        ];
        let chosen = choose(all, OUTPUT, |_| false, |_| true);
        assert_eq!(ids(&chosen.make), [2, 3]);
        assert_eq!(ids(&chosen.wait), [1]);
        assert_eq!(ids(chosen.next()), [1]);
    }

    #[test]
    fn a_huge_window_is_copied_too() {
        let all = vec![want(1, 500.0, 5 * PIXELS_PER_FRAME), want(2, 600.0, 1)];
        let chosen = choose(all, OUTPUT, |_| false, |_| true);
        assert_eq!(ids(&chosen.make), [1]);
        assert_eq!(ids(&chosen.wait), [2]);
    }

    /// Their textures are made while the GPU draws this frame.
    #[test]
    fn a_large_window_waits_for_its_textures() {
        let half = PIXELS_PER_FRAME / 2;
        let all = vec![
            want(1, 500.0, half),
            want(2, 600.0, half),
            want(3, 700.0, 1),
        ];
        let chosen = choose(all.clone(), OUTPUT, |_| false, |_| false);
        assert_eq!(ids(&chosen.make), [3], "a small one has no need to");
        assert_eq!(ids(chosen.next()), [1, 2]);
        let small = choose(all[2..].to_vec(), OUTPUT, |_| false, |_| false);
        assert_eq!(ids(&small.make), [3]);
    }

    #[test]
    fn copies_wait_for_uploads_but_not_for_ever() {
        let mut held = false;
        let mut frames = |uploaded| [(); 4].map(|()| hold_back(uploaded, &mut held));
        assert_eq!(frames(UPLOADED), [false; 4]);
        assert_eq!(frames(UPLOADED + 1), [true, false, true, false]);
    }

    #[test]
    fn a_copy_is_halved_until_it_is_tiny() {
        let (first, more) = steps((2880, 1800));
        assert_eq!(first, (1440, 900));
        assert_eq!((more[0].between, more[0].size), ((720, 900), (720, 450)));
        assert_eq!(more.len(), 5);
        assert_eq!(steps((64, 40)), ((32, 20), vec![]));
        assert_eq!(steps((1, 1)), ((1, 1), vec![]));
    }

    /// The few reads of an exact half see what all of them would.
    #[test]
    fn an_exact_half_is_filtered_as_any_other() {
        // What the filter makes of a row of pixels at `x`, as the GPU reads between two of them.
        let row: Vec<f32> = (0..64).map(|i| ((i * 37) % 64) as f32 / 64.0).collect();
        let read = |x: f32| {
            let at = x - 0.5;
            let (i, part) = (at.floor() as usize, at.fract());
            row[i] * (1.0 - part) + row[i + 1] * part
        };
        let filter = |(middle, taps): (f32, [[f32; 4]; TAPS]), x: f32| {
            let mut sum = middle * read(x);
            let mut weights = middle;
            for [offset, weight, ..] in taps {
                sum += weight * (read(x - offset) + read(x + offset));
                weights += 2.0 * weight;
            }
            sum / weights
        };
        let few = lanczos2(64, 32);
        assert_eq!(few.1.iter().filter(|t| t[1] != 0.0).count(), 2);
        // A hair off, and it takes all of them.
        let all = lanczos2(6_400_001, 3_200_000);
        for x in [16.0, 20.0, 34.0, 48.0] {
            let (few, all) = (filter(few, x), filter(all, x));
            assert!((few - all).abs() < 1e-3, "{few} {all}");
        }
    }

    /// A video in a small picture is not held back, also not while the overview opens.
    #[test]
    fn a_new_picture_of_a_window_in_sight_never_waits() {
        let whole = PIXELS_PER_FRAME;
        let all = (0..10).map(|i| want(i, 50.0 * i as f32, whole)).collect();
        let chosen = choose(all, OUTPUT, |of| of.0 < 8, |of| of.0 > 7);
        assert_eq!(ids(&chosen.make), [0, 1, 2, 3, 4, 5, 6, 7, 9]);
        assert_eq!(ids(&chosen.wait), [8]);
    }
}
