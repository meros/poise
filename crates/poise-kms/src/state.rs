//! What a screen shows, as a value that can be kept, compared and changed.

use std::sync::Arc;

use drm::control::{Mode, connector, framebuffer, plane};
use poise_buffer::Format;
use poise_math::YuvCoding;
use poise_types::OutputTransform;

/// What one screen shows, or that it is dark. Everything in it stays until it is changed; what goes
/// with one commit alone is an [`Update`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum OutputState {
    #[default]
    Off,
    On(Lit),
}

impl OutputState {
    #[must_use]
    pub const fn lit(&self) -> Option<&Lit> {
        match self {
            Self::On(lit) => Some(lit),
            Self::Off => None,
        }
    }
}

/// A screen that is on.
#[derive(Debug, PartialEq, Eq)]
pub struct Lit {
    pub mode: Mode,
    pub connector: connector::Handle,
    /// Variable refresh rate.
    pub vrr: bool,
    pub gamma: Gamma,
    pub signal: Signal,
    /// The planes in use, in any order. All others of the screen are off.
    pub layers: Vec<Layer>,
}

impl Clone for Lit {
    fn clone(&self) -> Self {
        Self {
            mode: self.mode,
            connector: self.connector,
            vrr: self.vrr,
            gamma: self.gamma.clone(),
            signal: self.signal,
            layers: self.layers.clone(),
        }
    }

    /// Without new memory for as many layers as before, as each frame does this.
    fn clone_from(&mut self, new: &Self) {
        self.mode = new.mode;
        self.connector = new.connector;
        self.vrr = new.vrr;
        self.gamma.clone_from(&new.gamma);
        self.signal = new.signal;
        self.layers.clone_from(&new.layers);
    }
}

/// What the colours go through last, on their way out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Gamma {
    /// As it is: something else sets it.
    #[default]
    Left,
    /// Colours go out as they are.
    Off,
    /// As many steps as the card's table has, see [`Self::of_table`].
    Ramp(Arc<[GammaStep]>),
}

impl Gamma {
    /// `table` has all steps of red, then of green, then of blue, as an app hands them over. They
    /// become `steps`, with straight lines between those of the app: a ramp that rises still does.
    #[must_use]
    pub fn of_table(table: &[u16], steps: u32) -> Self {
        let given = table.len() / 3;
        if given == 0 {
            return Self::Off;
        }
        let last = (given - 1) as u64;
        let end = u64::from(steps).saturating_sub(1).max(1);
        let value = |color: usize, step: u64| {
            let at = |i: u64| u64::from(table[color * given + i as usize]);
            let (below, part) = (step * last / end, step * last % end);
            let (from, to) = (at(below), at((below + 1).min(last)));
            ((from * (end - part) + to * part + end / 2) / end) as u16
        };
        let step = |step| GammaStep {
            red: value(0, step),
            green: value(1, step),
            blue: value(2, step),
        };
        Self::Ramp((0..steps.into()).map(step).collect())
    }
}

/// One step of a gamma ramp, `0..=0xffff`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GammaStep {
    pub red: u16,
    pub green: u16,
    pub blue: u16,
}

/// How the colours go over the cable. The default is SDR.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Signal {
    pub hdr: Option<HdrMetadata>,
    pub colors: SignalColors,
    /// The most bits for a colour. It changes only with a mode. `None`: as it is.
    pub max_bpc: Option<u8>,
}

impl Signal {
    /// Whether a cable that carries `self` has to change for `wanted`.
    #[must_use]
    pub fn becomes(&self, wanted: &Self) -> bool {
        (self.hdr, self.colors) != (wanted.hdr, wanted.colors)
            || (wanted.max_bpc.is_some() && wanted.max_bpc != self.max_bpc)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SignalColors {
    /// What the mode asks for: sRGB on nearly all screens.
    #[default]
    Default,
    Bt2020Rgb,
}

/// What an HDR10 screen is told about the picture, in the units of CTA-861-G.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HdrMetadata {
    /// 2 is PQ, 3 is HLG.
    pub eotf: u8,
    /// Red, green, blue: x and y in steps of 0.00002.
    pub primaries: [[u16; 2]; 3],
    pub white: [u16; 2],
    /// cd/m².
    pub max_luminance: u16,
    /// 0.0001 cd/m².
    pub min_luminance: u16,
    /// The brightest pixel, and the brightest average of a frame, cd/m².
    pub max_cll: u16,
    pub max_fall: u16,
}

impl HdrMetadata {
    /// From the bytes of the kernel's `struct hdr_output_metadata`. `None`: it is another one.
    #[must_use]
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != 32 || bytes[..4] != [0; 4] || bytes[5] != 0 {
            return None;
        }
        let number = |i: usize| u16::from_ne_bytes([bytes[6 + 2 * i], bytes[7 + 2 * i]]);
        let point = |i| [number(i), number(i + 1)];
        Some(Self {
            eotf: bytes[4],
            primaries: [point(0), point(2), point(4)],
            white: point(6),
            max_luminance: number(8),
            min_luminance: number(9),
            max_cll: number(10),
            max_fall: number(11),
        })
    }
}

/// A picture on a plane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layer {
    pub plane: plane::Handle,
    pub picture: Framebuffer,
    pub crop: Crop,
    pub place: Place,
    /// How the picture is turned on its way to the screen, as [`OutputTransform`] counts.
    pub transform: OutputTransform,
    /// `0xffff` hides what is below.
    pub alpha: u16,
    /// For a picture in YUV. One in RGB always has the full range.
    pub coding: YuvCoding,
}

/// The part of a picture that shows, in pixels with 16 bits after the point, as the kernel has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Crop {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Crop {
    /// In pixels. What is less than 0 becomes 0.
    #[must_use]
    pub fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        let [x, y, width, height] = [x, y, width, height].map(|v| (v * 65536.0).round() as u32);
        Self {
            x,
            y,
            width,
            height,
        }
    }

    #[must_use]
    pub fn whole((width, height): (u32, u32)) -> Self {
        Self::new(0.0, 0.0, width.into(), height.into())
    }
}

/// Where a picture goes, in pixels of the mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// A buffer that the card can show. Clones are the same one, and the card keeps it for as long as
/// there is one.
#[derive(Debug, Clone)]
pub struct Framebuffer(Arc<Shown>);

#[derive(Debug)]
struct Shown {
    id: framebuffer::Handle,
    format: Format,
}

impl Framebuffer {
    pub(crate) fn new(id: framebuffer::Handle, format: Format) -> Self {
        Self(Arc::new(Shown { id, format }))
    }

    pub(crate) fn id(&self) -> framebuffer::Handle {
        self.0.id
    }

    pub(crate) fn is_only_one(&self) -> bool {
        Arc::strong_count(&self.0) == 1
    }

    /// How the card reads it: without alpha where that was asked for.
    #[must_use]
    pub fn format(&self) -> Format {
        self.0.format
    }
}

impl PartialEq for Framebuffer {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for Framebuffer {}

#[cfg(test)]
mod tests {
    use super::*;

    fn red(gamma: &Gamma) -> Vec<u16> {
        let Gamma::Ramp(steps) = gamma else {
            panic!("no ramp: {gamma:?}");
        };
        steps.iter().map(|step| step.red).collect()
    }

    #[test]
    fn a_ramp_of_the_right_size_stays_as_it_is() {
        let ramp = Gamma::of_table(&[0, 5, 9, 1, 6, 10, 2, 7, 11], 3);
        let step = |red, green, blue| GammaStep { red, green, blue };
        let same = [step(0, 1, 2), step(5, 6, 7), step(9, 10, 11)];
        assert_eq!(ramp, Gamma::Ramp(same.into()));
    }

    #[test]
    fn a_ramp_is_stretched_to_the_table_of_the_card() {
        let table = [0, 100, 400].repeat(3);
        assert_eq!(red(&Gamma::of_table(&table, 5)), [0, 50, 100, 250, 400]);
        assert_eq!(red(&Gamma::of_table(&table, 2)), [0, 400]);
        // Intel's largest.
        let all: Vec<u16> = (0..256).map(|i| (i * 0xffff / 255) as u16).collect();
        let long = red(&Gamma::of_table(&all.repeat(3), 262_145));
        assert_eq!((long.len(), long[0], long[262_144]), (262_145, 0, 0xffff));
        assert!(long.is_sorted());
    }

    #[test]
    fn odd_sizes_do_no_harm() {
        assert_eq!(Gamma::of_table(&[], 256), Gamma::Off);
        assert_eq!(red(&Gamma::of_table(&[7, 7, 7], 3)), [7, 7, 7]);
        assert_eq!(red(&Gamma::of_table(&[1, 2].repeat(3), 1)), [1]);
        assert!(red(&Gamma::of_table(&[1, 2].repeat(3), 0)).is_empty());
    }
}
