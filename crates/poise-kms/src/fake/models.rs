//! The cards that a [`super::FakeCard`] can be.

use drm::control::{PlaneType, RawResourceHandle, from_u32};
use poise_buffer::{Format, FormatSet, Fourcc, Modifier};
use rustix::io::Errno;

use super::{Attempt, Seen, SeenLayer};
use crate::properties::{Kind, Objects, Plane, Property};

/// Two screens, a primary, an overlay and a cursor plane for each, and two connectors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Model {
    /// The kernel's virtual card, as [`super::compare`] finds it.
    Vkms,
    /// One with every property that Poise uses, and overlays that can be on either screen.
    Full,
}

/// What one kind of driver is known to refuse, or to leave out (docs/internals/QUIRKS.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Driver {
    /// An older Intel: the screens share too little bandwidth for packed layouts on both, or for one
    /// more layer on top of that.
    LittleBandwidth,
    /// NVIDIA's own: a commit with a fence is wrong, and no flip has a number.
    NoFences,
    /// virtio: one layer, which covers its screen.
    OnlyWholeScreens,
}

impl Driver {
    pub const ALL: [Self; 3] = [
        Self::LittleBandwidth,
        Self::NoFences,
        Self::OnlyWholeScreens,
    ];

    pub(super) fn refuses(self, attempt: &Attempt) -> Option<Errno> {
        let mut screens = attempt.screens.iter();
        match self {
            Self::LittleBandwidth => {
                let layers = screens.flat_map(|s| &s.layers);
                let big = layers.filter(|l| l.buffer.0 > 256);
                let cost = |l: &SeenLayer| 1 + u32::from(l.format.modifier != Modifier::Linear);
                (big.map(cost).sum::<u32>() > 3).then_some(Errno::NOSPC)
            }
            Self::NoFences => attempt.sets("IN_FENCE_FD").then_some(Errno::INVAL),
            Self::OnlyWholeScreens => {
                let whole = |s: &Seen| {
                    let of_screen = [0, 0, s.size.0 as i32, s.size.1 as i32];
                    let mut layers = s.layers.iter().filter(|l| l.buffer.0 > 256);
                    layers.next().is_none_or(|l| l.place == of_screen) && layers.next().is_none()
                };
                (!screens.all(whole)).then_some(Errno::INVAL)
            }
        }
    }
}

type Row = (&'static str, Kind, u64);

fn names(all: &[(&str, u64)]) -> Vec<(String, u64)> {
    all.iter().map(|(n, v)| ((*n).to_owned(), *v)).collect()
}

fn choice(all: &[&str]) -> Kind {
    let numbered: Vec<_> = all.iter().zip(0..).map(|(n, v)| (*n, v)).collect();
    Kind::Enum(names(&numbered))
}

fn blob(name: &'static str) -> Row {
    (name, Kind::Blob, 0)
}

const YES_NO: Kind = Kind::Range(0, 1);
const FULL_RANGE: Kind = Kind::Range(0, u32::MAX as u64);
const SIGNED: Kind = Kind::Signed(i32::MIN as i64, i32::MAX as i64);
const LENGTH: Kind = Kind::Range(0, i32::MAX as u64);

impl Model {
    fn crtc(self) -> Vec<Row> {
        let mut all = vec![
            ("ACTIVE", YES_NO, 0),
            blob("MODE_ID"),
            ("VRR_ENABLED", YES_NO, 0),
            blob("GAMMA_LUT"),
            ("GAMMA_LUT_SIZE", FULL_RANGE, 256),
        ];
        if self == Self::Full {
            all.extend([blob("DEGAMMA_LUT"), blob("CTM")]);
        }
        all
    }

    fn connector(self) -> Vec<Row> {
        let mut all = vec![
            ("CRTC_ID", Kind::Object, 0),
            ("link-status", choice(&["Good", "Bad"]), 0),
        ];
        if self == Self::Full {
            let colors = names(&[("Default", 0), ("BT2020_RGB", 9), ("BT2020_YCC", 10)]);
            all.extend([
                blob("HDR_OUTPUT_METADATA"),
                ("Colorspace", Kind::Enum(colors), 0),
                ("max bpc", Kind::Range(6, 12), 8),
            ]);
        }
        all
    }

    fn plane(self) -> Vec<Row> {
        let turns = [
            ("rotate-0", 0),
            ("rotate-90", 1),
            ("rotate-180", 2),
            ("rotate-270", 3),
            ("reflect-x", 4),
            ("reflect-y", 5),
        ];
        let matrices = [
            "ITU-R BT.601 YCbCr",
            "ITU-R BT.709 YCbCr",
            "ITU-R BT.2020 YCbCr",
        ];
        let ranges = ["YCbCr limited range", "YCbCr full range"];
        let mut all = vec![
            ("CRTC_ID", Kind::Object, 0),
            ("FB_ID", Kind::Object, 0),
            ("IN_FENCE_FD", Kind::Signed(-1, i32::MAX.into()), u64::MAX),
            ("SRC_X", FULL_RANGE, 0),
            ("SRC_Y", FULL_RANGE, 0),
            ("SRC_W", FULL_RANGE, 0),
            ("SRC_H", FULL_RANGE, 0),
            ("CRTC_X", SIGNED, 0),
            ("CRTC_Y", SIGNED, 0),
            ("CRTC_W", LENGTH, 0),
            ("CRTC_H", LENGTH, 0),
            ("rotation", Kind::Bits(names(&turns)), 1),
            ("COLOR_ENCODING", choice(&matrices), 0),
            ("COLOR_RANGE", choice(&ranges), 1),
        ];
        if self == Self::Full {
            let blend = choice(&["None", "Pre-multiplied", "Coverage"]);
            all.extend([
                ("alpha", Kind::Range(0, 0xffff), 0xffff),
                ("pixel blend mode", blend, 1),
                blob("FB_DAMAGE_CLIPS"),
                ("zpos", Kind::Range(0, 255), 0),
            ]);
        }
        all
    }

    /// Every property that Poise uses.
    pub fn used() -> [Vec<&'static str>; 3] {
        let full = Self::Full;
        let all = [full.crtc(), full.connector(), full.plane()];
        all.map(|rows| rows.into_iter().map(|row| row.0).collect())
    }

    pub(crate) fn objects(self) -> Objects {
        let mut next = 30;
        // A property has one number for all objects of a kind, as in the kernel.
        let mut numbered = |rows: Vec<Row>| -> Vec<Property> {
            let rows = rows.into_iter().map(|(name, kind, value)| {
                next += 1;
                Property {
                    id: next,
                    name: name.to_owned(),
                    kind,
                    value,
                }
            });
            rows.collect()
        };
        let [crtc, connector, plane] = [self.crtc(), self.connector(), self.plane()];
        let [crtc, connector, plane] = [crtc, connector, plane].map(&mut numbered);
        let crtcs = [100, 101].map(object);
        let kinds = [PlaneType::Primary, PlaneType::Overlay, PlaneType::Cursor];
        let planes = (0..6).map(|i| {
            let kind = kinds[i as usize % 3];
            let layer = Plane {
                id: object(110 + i),
                kind,
                crtcs: match (self, kind) {
                    (Self::Full, PlaneType::Overlay) => crtcs.to_vec(),
                    _ => vec![crtcs[i as usize / 3]],
                },
                formats: formats(kind),
            };
            let mut all = plane.clone();
            if let Some(height) = all.iter_mut().find(|p| p.name == "zpos") {
                height.value = [0, 1, 255][i as usize % 3];
            }
            (layer, all)
        });
        Objects {
            crtcs: crtcs.map(|id| (id, crtc.clone())).to_vec(),
            connectors: [120, 121]
                .map(|id| (object(id), connector.clone()))
                .to_vec(),
            planes: planes.collect(),
        }
    }
}

fn formats(kind: PlaneType) -> FormatSet {
    let codes: &[_] = match kind {
        PlaneType::Cursor => &[Fourcc::Argb8888],
        PlaneType::Primary => &[Fourcc::Xrgb8888, Fourcc::Argb8888, Fourcc::Xrgb2101010],
        PlaneType::Overlay => &[Fourcc::Xrgb8888, Fourcc::Argb8888, Fourcc::Nv12],
    };
    let modifiers = [Modifier::Linear, Modifier::I915_y_tiled_gen12_rc_ccs];
    let layouts = &modifiers[..if kind == PlaneType::Cursor { 1 } else { 2 }];
    let of = |&code| {
        layouts
            .iter()
            .map(move |&modifier| Format { code, modifier })
    };
    codes.iter().flat_map(of).collect()
}

impl Objects {
    pub(crate) fn of(&mut self, object: u32) -> Option<&mut Vec<Property>> {
        let Self {
            crtcs,
            connectors,
            planes,
        } = self;
        let crtcs = crtcs.iter_mut().map(|c| (u32::from(c.0), &mut c.1));
        let connectors = connectors.iter_mut().map(|c| (u32::from(c.0), &mut c.1));
        let planes = planes.iter_mut().map(|p| (u32::from(p.0.id), &mut p.1));
        let mut all = crtcs.chain(connectors).chain(planes);
        all.find(|o| o.0 == object).map(|o| o.1)
    }
}

/// # Panics
///
/// `id` is 0.
pub(crate) fn object<T: From<RawResourceHandle>>(id: u32) -> T {
    from_u32(id).expect("no object is number 0")
}
