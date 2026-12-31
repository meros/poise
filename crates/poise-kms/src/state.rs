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
    /// As many steps as the card's table has.
    Ramp(Arc<[GammaStep]>),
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
