//! What a card has and can do, from the names of its properties.

use std::io;

use drm::control::{PlaneType, connector, crtc, plane};
use poise_buffer::FormatSet;
use poise_math::{YuvMatrix, YuvRange};

use crate::state::{HdrMetadata, Signal, SignalColors};

/// The parts of a card, as the kernel lists them.
#[derive(Debug, Clone, Default)]
pub struct Objects {
    pub crtcs: Vec<(crtc::Handle, Vec<Property>)>,
    pub connectors: Vec<(connector::Handle, Vec<Property>)>,
    pub planes: Vec<(Plane, Vec<Property>)>,
}

/// A layer of a screen.
#[derive(Debug, Clone)]
pub struct Plane {
    pub id: plane::Handle,
    pub kind: PlaneType,
    /// The screens it can be on, one at a time.
    pub crtcs: Vec<crtc::Handle>,
    pub formats: FormatSet,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Property {
    pub id: u32,
    pub name: String,
    pub kind: Kind,
    /// Now.
    pub value: u64,
}

/// The values that a property takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Range(u64, u64),
    Signed(i64, i64),
    /// By name, one of them.
    Enum(Vec<(String, u64)>),
    /// By name, the number of a bit for each.
    Bits(Vec<(String, u64)>),
    Blob,
    /// Another object.
    Object,
}

/// The number that the kernel has for a property.
pub type Id = u32;

/// The properties that Poise writes, found once so that a frame looks up no name.
#[derive(Debug)]
pub struct Properties {
    pub crtcs: Vec<(crtc::Handle, CrtcProperties)>,
    pub connectors: Vec<(connector::Handle, ConnectorProperties)>,
    pub planes: Vec<(Plane, PlaneProperties)>,
}

#[derive(Debug, Clone, Copy)]
pub struct CrtcProperties {
    pub active: Id,
    pub mode: Id,
    pub vrr: Option<Id>,
    pub gamma: Option<Id>,
    /// How many the card's ramp has.
    pub gamma_steps: u32,
    /// Poise does not use these two, and clears what another program left in them.
    pub degamma: Option<Id>,
    pub ctm: Option<Id>,
}

#[derive(Debug, Clone, Copy)]
pub struct ConnectorProperties {
    pub crtc: Id,
    pub link_status: Option<Id>,
    pub hdr: Option<Id>,
    pub max_bpc: Option<Id>,
    /// The most that `max_bpc` takes.
    pub most_bpc: u8,
    default_colors: Option<Choice>,
    bt2020_rgb: Option<Choice>,
}

#[derive(Debug, Clone, Copy)]
pub struct PlaneProperties {
    pub crtc: Id,
    pub picture: Id,
    /// x, y, width, height.
    pub crop: [Id; 4],
    pub place: [Id; 4],
    pub rotation: Option<Id>,
    pub alpha: Option<Id>,
    /// Blending as apps expect it. Another program may have left another way.
    pub blend: Option<Choice>,
    pub fence: Option<Id>,
    pub damage: Option<Id>,
    /// How far in front it is now. Poise leaves that as it is.
    pub height: Option<u64>,
    matrix: [Option<Choice>; 3],
    range: [Option<Choice>; 2],
}

/// A property with one of its values.
pub type Choice = (Id, u64);

impl Properties {
    /// # Errors
    ///
    /// The card lacks one that every card with atomic commits has.
    pub fn of(objects: &Objects) -> io::Result<Self> {
        let crtcs = objects.crtcs.iter().map(|(id, all)| {
            let of = CrtcProperties {
                active: must(all, "ACTIVE")?,
                mode: must(all, "MODE_ID")?,
                vrr: find(all, "VRR_ENABLED"),
                gamma: find(all, "GAMMA_LUT"),
                gamma_steps: named(all, "GAMMA_LUT_SIZE").map_or(0, |p| p.value as u32),
                degamma: find(all, "DEGAMMA_LUT"),
                ctm: find(all, "CTM"),
            };
            Ok((*id, of))
        });
        let connectors = objects.connectors.iter().map(|(id, all)| {
            let of = ConnectorProperties {
                crtc: must(all, "CRTC_ID")?,
                link_status: find(all, "link-status"),
                hdr: find(all, "HDR_OUTPUT_METADATA"),
                max_bpc: find(all, "max bpc"),
                most_bpc: match named(all, "max bpc").map(|p| &p.kind) {
                    Some(Kind::Range(_, most)) => u8::try_from(*most).unwrap_or(u8::MAX),
                    _ => 0,
                },
                default_colors: choice(all, "Colorspace", "Default"),
                bt2020_rgb: choice(all, "Colorspace", "BT2020_RGB"),
            };
            Ok((*id, of))
        });
        let planes = objects.planes.iter().map(|(plane, all)| {
            let four = |names: [&str; 4]| -> io::Result<[Id; 4]> {
                let [x, y, width, height] = names.map(|name| must(all, name));
                Ok([x?, y?, width?, height?])
            };
            let of = PlaneProperties {
                crtc: must(all, "CRTC_ID")?,
                picture: must(all, "FB_ID")?,
                crop: four(["SRC_X", "SRC_Y", "SRC_W", "SRC_H"])?,
                place: four(["CRTC_X", "CRTC_Y", "CRTC_W", "CRTC_H"])?,
                rotation: find(all, "rotation"),
                alpha: find(all, "alpha"),
                blend: choice(all, "pixel blend mode", "Pre-multiplied"),
                fence: find(all, "IN_FENCE_FD"),
                damage: find(all, "FB_DAMAGE_CLIPS"),
                height: named(all, "zpos").map(|p| p.value),
                matrix: [
                    "ITU-R BT.601 YCbCr",
                    "ITU-R BT.709 YCbCr",
                    "ITU-R BT.2020 YCbCr",
                ]
                .map(|name| choice(all, "COLOR_ENCODING", name)),
                range: ["YCbCr limited range", "YCbCr full range"]
                    .map(|name| choice(all, "COLOR_RANGE", name)),
            };
            Ok((plane.clone(), of))
        });
        Ok(Self {
            crtcs: crtcs.collect::<io::Result<_>>()?,
            connectors: connectors.collect::<io::Result<_>>()?,
            planes: planes.collect::<io::Result<_>>()?,
        })
    }

    pub fn crtc(&self, id: crtc::Handle) -> Option<&CrtcProperties> {
        self.crtcs.iter().find(|c| c.0 == id).map(|c| &c.1)
    }

    pub fn connector(&self, id: connector::Handle) -> Option<&ConnectorProperties> {
        self.connectors.iter().find(|c| c.0 == id).map(|c| &c.1)
    }

    pub fn plane(&self, id: plane::Handle) -> Option<&PlaneProperties> {
        self.planes.iter().find(|p| p.0.id == id).map(|p| &p.1)
    }
}

impl ConnectorProperties {
    /// What the cable carries by the kernel's word, in `all` of the connector's properties. `None`:
    /// something that Poise does not know.
    pub fn signal(
        &self,
        all: &[Property],
        blob: impl Fn(u64) -> io::Result<Vec<u8>>,
    ) -> Option<Signal> {
        let value = |id: Id| all.iter().find(|p| p.id == id).map(|p| p.value);
        let hdr = match self.hdr.and_then(value) {
            None | Some(0) => None,
            Some(id) => Some(HdrMetadata::from_bytes(&blob(id).ok()?)?),
        };
        let is = |choice: Option<Choice>| choice.is_some_and(|(id, v)| value(id) == Some(v));
        let colors = if is(self.bt2020_rgb) {
            SignalColors::Bt2020Rgb
        } else if self.default_colors.is_none() || is(self.default_colors) {
            SignalColors::Default
        } else {
            return None;
        };
        Some(Signal {
            hdr,
            colors,
            max_bpc: self.max_bpc.and_then(value).map(|bits| bits as u8),
        })
    }

    pub const fn colors(&self, colors: SignalColors) -> Option<Choice> {
        match colors {
            SignalColors::Default => self.default_colors,
            SignalColors::Bt2020Rgb => self.bt2020_rgb,
        }
    }
}

impl PlaneProperties {
    pub const fn matrix(&self, matrix: YuvMatrix) -> Option<Choice> {
        match matrix {
            YuvMatrix::Bt601 => self.matrix[0],
            YuvMatrix::Bt709 => self.matrix[1],
            YuvMatrix::Bt2020 => self.matrix[2],
        }
    }

    pub const fn range(&self, range: YuvRange) -> Option<Choice> {
        match range {
            YuvRange::Narrow => self.range[0],
            YuvRange::Full => self.range[1],
        }
    }
}

pub fn named<'a>(all: &'a [Property], name: &str) -> Option<&'a Property> {
    all.iter().find(|p| p.name == name)
}

fn find(all: &[Property], name: &str) -> Option<Id> {
    named(all, name).map(|p| p.id)
}

fn must(all: &[Property], name: &str) -> io::Result<Id> {
    let missing = || io::Error::new(io::ErrorKind::Unsupported, format!("no property {name}"));
    find(all, name).ok_or_else(missing)
}

fn choice(all: &[Property], name: &str, value: &str) -> Option<Choice> {
    let property = named(all, name)?;
    let Kind::Enum(values) = &property.kind else {
        return None;
    };
    let value = values.iter().find(|v| v.0 == value)?;
    Some((property.id, value.1))
}
