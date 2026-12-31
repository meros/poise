//! What the tests of this crate share: states made at random, and a count of allocations.

use std::alloc::{GlobalAlloc, Layout as Memory, System};
use std::cell::Cell;
use std::sync::Arc;

use drm::control::{Mode, PlaneType, crtc};
use poise_math::{YuvCoding, YuvMatrix, YuvRange};
use poise_types::OutputTransform;
use proptest::prelude::*;

use crate::properties::Objects;
use crate::state::{
    Crop, Framebuffer, Gamma, GammaStep, HdrMetadata, Layer, Lit, OutputState, Place, Signal,
    SignalColors,
};

/// The size of all test buffers.
pub const BUFFER: (u32, u32) = (1024, 768);

pub fn mode(number: u8) -> Mode {
    let (width, height, clock) =
        [(1024, 768, 65_000), (1024, 768, 78_750), (800, 600, 40_000)][usize::from(number)];
    drm_ffi::drm_mode_modeinfo {
        clock,
        hdisplay: width,
        hsync_start: width + 24,
        hsync_end: width + 160,
        htotal: width + 320,
        vdisplay: height,
        vsync_start: height + 3,
        vsync_end: height + 9,
        vtotal: height + 38,
        ..Default::default()
    }
    .into()
}

pub const HDR: HdrMetadata = HdrMetadata {
    eotf: 2,
    primaries: [[34_000, 16_000], [13_250, 34_500], [7_500, 3_000]],
    white: [15_635, 16_450],
    max_luminance: 1000,
    min_luminance: 50,
    max_cll: 1000,
    max_fall: 400,
};

/// A state without the things of a card: [`Draft::on`] puts in those of one.
#[derive(Debug, Clone)]
pub struct Draft {
    pub mode: u8,
    /// The connector of the other screen.
    swapped: bool,
    vrr: bool,
    /// `Some(None)`: off. `None`: left as it is.
    gamma: Option<Option<u16>>,
    signal: Signal,
    /// 0 to 2: its own primary, overlay and cursor plane. 3: the overlay of the other screen.
    layers: Vec<(usize, DraftLayer)>,
}

#[derive(Debug, Clone)]
struct DraftLayer {
    picture: usize,
    crop: [u32; 4],
    place: Place,
    transform: OutputTransform,
    alpha: u16,
    coding: YuvCoding,
}

impl Draft {
    /// `pictures`: ones for a cursor plane, then ones for others.
    pub fn on(
        &self,
        card: &Objects,
        screen: crtc::Handle,
        pictures: &[Vec<Framebuffer>; 2],
    ) -> OutputState {
        let own = usize::from(card.crtcs[0].0 != screen);
        let layers = self.layers.iter().map(|(plane, layer)| {
            let plane = match plane {
                3 => (1 - own) * 3 + 1,
                _ => own * 3 + plane,
            };
            let plane = &card.planes[plane].0;
            let pictures = match plane.kind {
                PlaneType::Cursor => &pictures[0],
                _ => &pictures[1],
            };
            let [x, y, width, height] = layer.crop;
            Layer {
                plane: plane.id,
                picture: pictures[layer.picture % pictures.len()].clone(),
                crop: Crop {
                    x,
                    y,
                    width,
                    height,
                },
                place: layer.place,
                transform: layer.transform,
                alpha: layer.alpha,
                coding: layer.coding,
            }
        });
        let ramp = |top: u16| -> Arc<[GammaStep]> {
            let step = |i: u16| GammaStep {
                red: top / 256 * i,
                green: top / 300 * i,
                blue: i,
            };
            (0..256).map(step).collect()
        };
        OutputState::On(Lit {
            mode: mode(self.mode),
            connector: card.connectors[own ^ usize::from(self.swapped)].0,
            vrr: self.vrr,
            gamma: match self.gamma {
                None => Gamma::Left,
                Some(top) => top.map_or(Gamma::Off, |top| Gamma::Ramp(ramp(top))),
            },
            signal: self.signal,
            layers: layers.collect(),
        })
    }
}

/// `None`: dark. Most have the first mode and their own connector, so that many need no mode set.
pub fn draft() -> impl Strategy<Value = Option<Draft>> {
    let colors = prop_oneof![Just(SignalColors::Default), Just(SignalColors::Bt2020Rgb)];
    let bits = prop_oneof![4 => Just(None), 1 => Just(Some(8)), 1 => Just(Some(10))];
    let signal = (prop::option::weighted(0.3, Just(HDR)), colors, bits);
    let signal = signal.prop_map(|(hdr, colors, max_bpc)| Signal {
        hdr,
        colors,
        max_bpc,
    });
    let ramp = prop_oneof![2 => Just(None), 1 => Just(Some(0xffff)), 1 => Just(Some(0x8000))];
    let gamma = prop::option::weighted(0.8, ramp);
    let plane = prop_oneof![9 => 0..3usize, 1 => Just(3)];
    let state = (
        prop_oneof![6 => Just(0u8), 1 => Just(1), 1 => Just(2)],
        prop::bool::weighted(0.1),
        any::<bool>(),
        gamma,
        signal,
        prop::collection::vec((plane, layer()), 0..4),
    );
    let state = state.prop_map(|(mode, swapped, vrr, gamma, signal, mut layers)| {
        // Mostly once each.
        layers.sort_by_key(|l: &(usize, _)| l.0);
        if layers.len() < 3 {
            layers.dedup_by_key(|l| l.0);
        }
        Draft {
            mode,
            swapped,
            vrr,
            gamma,
            signal,
            layers,
        }
    });
    prop::option::weighted(0.85, state)
}

fn layer() -> impl Strategy<Value = DraftLayer> {
    use OutputTransform as T;
    let turns = [
        T::Normal,
        T::Rotate90,
        T::Rotate180,
        T::Rotate270,
        T::Flipped,
        T::Flipped90,
        T::Flipped180,
        T::Flipped270,
    ];
    let matrices = [YuvMatrix::Bt601, YuvMatrix::Bt709, YuvMatrix::Bt2020];
    let coding = (
        prop::sample::select(matrices.to_vec()),
        prop::sample::select(&[YuvRange::Narrow, YuvRange::Full][..]),
    );
    // Few values each, so that parts of a state are often the same as before.
    let crop = prop_oneof![
        Just([0, 0, BUFFER.0 << 16, BUFFER.1 << 16]),
        Just([0x8000, 3 << 16, 100 << 16, 0x0010_8000]),
    ];
    let place = (prop::sample::select(&[-20, 0, 7][..]), 1..3u32);
    let place = place.prop_map(|(x, size)| Place {
        x,
        y: -x,
        width: 400 * size,
        height: 300 * size,
    });
    let turn = prop_oneof![Just(T::Normal), prop::sample::select(turns.to_vec())];
    let alpha = prop_oneof![Just(u16::MAX), Just(0x8000)];
    let all = (0..4usize, crop, place, turn, alpha, coding);
    all.prop_map(
        |(picture, crop, place, transform, alpha, (matrix, range))| DraftLayer {
            picture,
            crop,
            place,
            transform,
            alpha,
            coding: YuvCoding { matrix, range },
        },
    )
}

struct Counting;

#[global_allocator]
static COUNTING: Counting = Counting;

thread_local! {
    static COUNT: Cell<u64> = const { Cell::new(0) };
}

// SAFETY: forwards everything to `System`; counting does not allocate.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, memory: Memory) -> *mut u8 {
        let _ = COUNT.try_with(|count| count.set(count.get() + 1));
        // SAFETY: same contract as the caller's.
        unsafe { System.alloc(memory) }
    }

    unsafe fn dealloc(&self, at: *mut u8, memory: Memory) {
        // SAFETY: same contract as the caller's.
        unsafe { System.dealloc(at, memory) }
    }
}

/// How often `run` asks for memory. The default `realloc` asks through `alloc`.
pub fn allocations(run: impl FnOnce()) -> u64 {
    let before = COUNT.get();
    run();
    COUNT.get() - before
}
