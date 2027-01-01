use std::collections::HashMap;
use std::fs::File;
use std::os::fd::AsFd;

use poise_buffer::{Format, Fourcc, Modifier};
use proptest::prelude::*;

use poise_math::YuvMatrix;

use super::*;
use crate::fake::Model;
use crate::fake::models::object;
use crate::request::{hdr_bytes, mode_bytes};
use crate::state::{Crop, Framebuffer, Gamma, Place, SignalColors};
use crate::testing::{Draft, HDR, allocations, draft, mode};

/// The properties of a card's objects as numbers, changed by requests as the kernel would.
#[derive(Clone)]
struct Paper {
    objects: Objects,
    blobs: HashMap<u64, Vec<u8>>,
}

/// A value to compare: a blob by what is in it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Value {
    Is(u64),
    Data(Vec<u8>),
}
use Value::{Data, Is};

impl Paper {
    fn new(model: Model) -> Self {
        Self {
            objects: model.objects(),
            blobs: HashMap::new(),
        }
    }

    fn apply(&mut self, request: &mut Request) {
        let mut made = Vec::new();
        let blobs = &mut self.blobs;
        let create = |data: &[u8]| {
            let id = 1000 + blobs.len() as u64;
            blobs.insert(id, data.to_vec());
            Ok::<_, ()>(id)
        };
        request.fill_blobs(&mut made, create).expect("a blob");
        for (object, id, value) in sets(request) {
            let all = self.objects.of(object).expect("an object of the card");
            let property = all.iter_mut().find(|p| p.id == id);
            property.expect("a property of this object").value = value;
        }
    }

    fn value(&self, value: u64) -> Value {
        self.blobs
            .get(&value)
            .map_or(Is(value), |data| Data(data.clone()))
    }

    /// Every property of every object, by the object's number and the property's name.
    fn all(&self) -> HashMap<(u32, String), Value> {
        let mut objects = self.objects.clone();
        let crtcs = self.objects.crtcs.iter().map(|c| u32::from(c.0));
        let connectors = self.objects.connectors.iter().map(|c| u32::from(c.0));
        let planes = self.objects.planes.iter().map(|p| u32::from(p.0.id));
        let mut out = HashMap::new();
        for object in crtcs.chain(connectors).chain(planes) {
            for property in objects.of(object).expect("an object").drain(..) {
                out.insert((object, property.name), self.value(property.value));
            }
        }
        out
    }

    fn get(&self, object: impl Into<drm::control::RawResourceHandle>, name: &str) -> Value {
        self.all()[&(u32::from(object.into()), name.to_owned())].clone()
    }
}

/// Object, property, value.
fn sets(request: &Request) -> Vec<(u32, Id, u64)> {
    let counted = request.objects.iter().zip(&request.counts);
    let objects = counted.flat_map(|(o, n)| std::iter::repeat_n(*o, *n as usize));
    let values = request.properties.iter().zip(&request.values);
    objects.zip(values).map(|(o, (p, v))| (o, *p, *v)).collect()
}

fn names(request: &Request, objects: &Objects) -> Vec<(u32, String)> {
    let mut objects = objects.clone();
    let mut name = |object, id| {
        let all = objects.of(object).expect("an object");
        all.iter()
            .find(|p| p.id == id)
            .expect("a property")
            .name
            .clone()
    };
    sets(request)
        .into_iter()
        .map(|(o, p, _)| (o, name(o, p)))
        .collect()
}

/// What the card must have after a commit, written down property by property and without a look at
/// how `plan` gets there.
fn expected(before: &Paper, wanted: &[Wanted<'_>]) -> HashMap<(u32, String), Value> {
    let mut all = before.all();
    let is_wanted = |v: &Value| wanted.iter().any(|w| *v == Is(u32::from(w.0).into()));
    // Whatever was on these screens is on none, unless it is named below.
    let on: Vec<u32> = all
        .iter()
        .filter(|((_, name), v)| name == "CRTC_ID" && is_wanted(v))
        .map(|((object, _), _)| *object)
        .collect();
    for object in on {
        for name in ["CRTC_ID", "FB_ID"] {
            all.entry((object, name.to_owned()))
                .and_modify(|v| *v = Is(0));
        }
    }
    let mut set = |object: u32, name: &str, value: Value| {
        // A card without the property does the plain thing by itself.
        all.entry((object, name.to_owned()))
            .and_modify(|v| *v = value);
    };
    for (screen, state) in wanted {
        let screen = u32::from(*screen);
        let Some(lit) = state.lit() else {
            for name in ["ACTIVE", "MODE_ID", "VRR_ENABLED"] {
                set(screen, name, Is(0));
            }
            continue;
        };
        set(screen, "ACTIVE", Is(1));
        set(screen, "MODE_ID", Data(mode_bytes(lit.mode)));
        set(screen, "VRR_ENABLED", Is(lit.vrr.into()));
        set(screen, "DEGAMMA_LUT", Is(0));
        set(screen, "CTM", Is(0));
        match &lit.gamma {
            Gamma::Left => {}
            Gamma::Off => set(screen, "GAMMA_LUT", Is(0)),
            Gamma::Ramp(steps) => {
                let numbers = steps.iter().flat_map(|s| [s.red, s.green, s.blue, 0]);
                let bytes = numbers.flat_map(u16::to_ne_bytes).collect();
                set(screen, "GAMMA_LUT", Data(bytes));
            }
        }

        let connector = u32::from(lit.connector);
        set(connector, "CRTC_ID", Is(screen.into()));
        let hdr = lit
            .signal
            .hdr
            .map_or(Is(0), |hdr| Data(hdr_bytes(&hdr).to_vec()));
        set(connector, "HDR_OUTPUT_METADATA", hdr);
        let colors = match lit.signal.colors {
            SignalColors::Default => 0,
            SignalColors::Bt2020Rgb => 9,
        };
        set(connector, "Colorspace", Is(colors));
        if let Some(bits) = lit.signal.max_bpc {
            set(connector, "max bpc", Is(bits.into()));
        }

        for layer in &lit.layers {
            let plane = u32::from(layer.plane);
            set(plane, "CRTC_ID", Is(screen.into()));
            set(plane, "FB_ID", Is(u32::from(layer.picture.id()).into()));
            let (crop, place) = (layer.crop, layer.place);
            set(plane, "SRC_X", Is(crop.x.into()));
            set(plane, "SRC_Y", Is(crop.y.into()));
            set(plane, "SRC_W", Is(crop.width.into()));
            set(plane, "SRC_H", Is(crop.height.into()));
            set(plane, "CRTC_X", Is(i64::from(place.x) as u64));
            set(plane, "CRTC_Y", Is(i64::from(place.y) as u64));
            set(plane, "CRTC_W", Is(place.width.into()));
            set(plane, "CRTC_H", Is(place.height.into()));
            // 1, 2, 4, 8: against the clock by 0, 90, 180, 270. 16: left and right change places
            // before that. Seen on the virtual card, which writes to memory what it shows.
            let turn = match layer.transform {
                OutputTransform::Normal => 1,
                OutputTransform::Rotate90 => 2,
                OutputTransform::Rotate180 => 4,
                OutputTransform::Rotate270 => 8,
                OutputTransform::Flipped => 17,
                OutputTransform::Flipped90 => 18,
                OutputTransform::Flipped180 => 20,
                OutputTransform::Flipped270 => 24,
            };
            set(plane, "rotation", Is(turn));
            set(plane, "alpha", Is(layer.alpha.into()));
            set(plane, "pixel blend mode", Is(1));
            let yuv = layer.picture.format().code == Fourcc::Nv12;
            let matrix = match layer.coding.matrix {
                YuvMatrix::Bt601 => 0,
                YuvMatrix::Bt709 => 1,
                YuvMatrix::Bt2020 => 2,
            };
            let full = !yuv || layer.coding.range == YuvRange::Full;
            set(plane, "COLOR_RANGE", Is(full.into()));
            if yuv {
                set(plane, "COLOR_ENCODING", Is(matrix));
            }
        }
    }
    all
}

/// Whether a connector or a plane would be on two screens, or go from one straight to another.
fn is_shared(before: &Paper, wanted: &[Wanted<'_>]) -> bool {
    let was_on = |id: u32| match before.get(object::<crtc::Handle>(id), "CRTC_ID") {
        Is(screen) => screen,
        Data(_) => unreachable!("no blob"),
    };
    let mut users = HashMap::new();
    let stay = before.objects.connectors.iter().map(|c| u32::from(c.0));
    let planes = before.objects.planes.iter().map(|p| u32::from(p.0.id));
    for object in stay.chain(planes) {
        let screen = was_on(object);
        if screen != 0 && !wanted.iter().any(|w| u64::from(u32::from(w.0)) == screen) {
            users.insert(object, screen);
        }
    }
    for (screen, state) in wanted {
        let screen = u64::from(u32::from(*screen));
        let Some(lit) = state.lit() else { continue };
        for layer in &lit.layers {
            let plane = u32::from(layer.plane);
            if ![0, screen].contains(&was_on(plane)) || users.insert(plane, screen).is_some() {
                return true;
            }
        }
        if users.insert(lit.connector.into(), screen).is_some() {
            return true;
        }
    }
    false
}

fn picture(id: u32, code: Fourcc) -> Framebuffer {
    let modifier = Modifier::Linear;
    Framebuffer::new(object(id), Format { code, modifier })
}

fn pictures() -> [Vec<Framebuffer>; 2] {
    let codes = [
        Fourcc::Xrgb8888,
        Fourcc::Argb8888,
        Fourcc::Nv12,
        Fourcc::Nv12,
    ];
    let others = codes
        .into_iter()
        .zip(210..)
        .map(|(code, id)| picture(id, code));
    [
        vec![
            picture(201, Fourcc::Argb8888),
            picture(202, Fourcc::Argb8888),
        ],
        others.collect(),
    ]
}

/// As another program may leave a card: `lit` says which screens, and nothing is as usual.
fn left_by_another(lit: [bool; 2]) -> Paper {
    let mut paper = Paper::new(Model::Full);
    paper.blobs.insert(77, vec![7; 68]);
    let screens = [0, 1].map(|i| u64::from(u32::from(paper.objects.crtcs[i].0)));
    let odd = |all: &mut Vec<crate::properties::Property>, screen: Option<u64>| {
        for property in all {
            property.value = match property.name.as_str() {
                "ACTIVE" => screen.is_some().into(),
                "CRTC_ID" => screen.unwrap_or(0),
                "FB_ID" => screen.map_or(0, |_| 199),
                "IN_FENCE_FD" => u64::MAX,
                "rotation" => 1 << 5 | 1 << 1,
                "link-status" => 1,
                "GAMMA_LUT_SIZE" => 256,
                _ if property.kind == crate::properties::Kind::Blob => 77,
                _ => 3,
            };
        }
    };
    for i in 0..2 {
        let screen = lit[i].then_some(screens[i]);
        odd(&mut paper.objects.crtcs[i].1, screen);
        odd(&mut paper.objects.connectors[1 - i].1, screen);
        for plane in 0..3 {
            odd(&mut paper.objects.planes[i * 3 + plane].1, screen);
        }
    }
    paper
}

fn commits() -> impl Strategy<Value = Vec<([Option<Option<Draft>>; 2], bool)>> {
    let screens = [
        prop::option::weighted(0.8, draft()),
        prop::option::weighted(0.8, draft()),
    ];
    prop::collection::vec((screens, any::<bool>()), 1..12)
}

proptest! {
    #[test]
    fn a_request_makes_the_card_what_was_wanted(
        left in any::<Option<[bool; 2]>>(),
        commits in commits(),
    ) {
        let pictures = pictures();
        let mut paper = left.map_or_else(|| Paper::new(Model::Full), left_by_another);
        let card = Properties::of(&paper.objects).expect("all that is needed");
        let mut now = left_on(&paper.objects);
        let mut request = Request::default();
        for (drafts, flip) in commits {
            let screens = paper.objects.crtcs.iter().map(|c| c.0).zip(&drafts);
            let states: Vec<_> = screens.filter_map(|(screen, draft)| {
                let state = |d: &Draft| d.on(&paper.objects, screen, &pictures);
                Some((screen, draft.as_ref()?.as_ref().map_or(OutputState::Off, state)))
            }).collect();
            let wanted: Vec<Wanted> = states.iter().map(|(screen, state)| (*screen, state)).collect();
            let way = if flip { Way::Flip } else { Way::Modeset };
            let known = |screen| &now.iter().find(|n: &&(_, Known)| n.0 == screen).expect("a screen").1;

            let asked = plan(&now, &wanted, &[], way, true, &card, &mut request);
            let gamma = names(&request, &paper.objects).iter().any(|n| n.1 == "GAMMA_LUT");
            prop_assert!(!gamma, "a test has the ramp");

            let answer = plan(&now, &wanted, &[], way, false, &card, &mut request);
            prop_assert_eq!(asked, answer, "a test answers otherwise");
            let needs_modeset = flip && wanted.iter().any(|(screen, new)| match (known(*screen), new) {
                (Known::As(OutputState::Off), OutputState::Off) => false,
                (_, OutputState::Off) | (Known::As(OutputState::Off), _) => true,
                (Known::Left { .. }, OutputState::On(new)) => new.signal.max_bpc.is_some(),
                (Known::As(OutputState::On(old)), OutputState::On(new)) => {
                    let bits = new.signal.max_bpc;
                    old.mode != new.mode || old.connector != new.connector
                        || (bits.is_some() && bits != old.signal.max_bpc)
                }
            });
            match answer {
                Ok(()) => prop_assert!(!needs_modeset && !is_shared(&paper, &wanted)),
                Err(Refusal::NeedsModeset) => prop_assert!(needs_modeset),
                Err(Refusal::Taken(_)) => prop_assert!(is_shared(&paper, &wanted)),
                Err(other) => prop_assert!(false, "refused: {}", other),
            }
            if answer.is_err() {
                continue;
            }

            let mut after = paper.clone();
            after.apply(&mut request);
            let (was, is) = (paper.all(), after.all());
            let mut expected = expected(&paper, &wanted);
            for (screen, new) in &wanted {
                let Some(lit) = new.lit() else { continue };
                let connector = u32::from(lit.connector);
                // A bad link is trained with a mode, and at no other time.
                let fresh = known(*screen).lit().is_none();
                if !flip || fresh {
                    expected.insert((connector, "link-status".to_owned()), Is(0));
                }
                for layer in &lit.layers {
                    // Nothing says what this is for RGB.
                    let key = (u32::from(layer.plane), "COLOR_ENCODING".to_owned());
                    if layer.picture.format().code != Fourcc::Nv12 {
                        expected.insert(key.clone(), is[&key].clone());
                    }
                }
            }
            for (key, value) in &is {
                prop_assert_eq!(value, &expected[key], "{:?}", key);
            }

            // Some screens go black when a property is repeated.
            for (object, name) in names(&request, &paper.objects) {
                let connector = paper.objects.connectors.iter().any(|c| u32::from(c.0) == object);
                let known = wanted.iter().any(|(screen, _)| {
                    known(*screen).lit().is_some_and(|l| u32::from(l.connector) == object)
                });
                if flip && connector && known {
                    let key = (object, name);
                    prop_assert_ne!(&was[&key], &is[&key], "{:?} is repeated", key);
                }
            }

            for (screen, state) in &states {
                let known = now.iter_mut().find(|n| n.0 == *screen).expect("a screen");
                known.1 = Known::As(state.clone());
            }
            paper = after;
            for way in [Way::Flip, Way::Tear] {
                plan(&now, &wanted, &[], way, false, &card, &mut request).expect("it is so already");
                prop_assert!(request.is_empty(), "{:?}", names(&request, &paper.objects));
            }
        }
    }
}

/// A lit screen with a primary and an overlay, on a card where it is known.
struct Desk {
    objects: Objects,
    card: Properties,
    now: CardState,
    screen: crtc::Handle,
    lit: Lit,
    request: Request,
}

fn desk(model: Model) -> Desk {
    let objects = model.objects();
    let screen = objects.crtcs[0].0;
    let layer = |plane: usize, id| Layer {
        plane: objects.planes[plane].0.id,
        picture: picture(id, Fourcc::Xrgb8888),
        crop: Crop::whole((1024, 768)),
        place: Place {
            x: 0,
            y: 0,
            width: 1024,
            height: 768,
        },
        transform: OutputTransform::Normal,
        alpha: u16::MAX,
        coding: YuvCoding::default(),
    };
    let lit = Lit {
        mode: mode(0),
        connector: objects.connectors[0].0,
        vrr: false,
        gamma: Gamma::Off,
        signal: Signal::default(),
        layers: vec![layer(0, 210), layer(1, 211)],
    };
    let other = objects.crtcs[1].0;
    Desk {
        card: Properties::of(&objects).expect("all that is needed"),
        now: vec![
            (screen, Known::As(OutputState::On(lit.clone()))),
            (other, Known::As(OutputState::Off)),
        ],
        objects,
        screen,
        lit,
        request: Request::default(),
    }
}

impl Desk {
    /// The names of what is sent for `change`.
    fn plan(
        &mut self,
        way: Way,
        updates: &[Update<'_>],
        change: impl FnOnce(&mut Lit),
    ) -> Result<Vec<String>, Refusal> {
        let mut new = self.lit.clone();
        change(&mut new);
        let new = OutputState::On(new);
        let Self {
            now, card, request, ..
        } = self;
        plan(
            now,
            &[(self.screen, &new)],
            updates,
            way,
            false,
            card,
            request,
        )?;
        Ok(names(&self.request, &self.objects)
            .into_iter()
            .map(|n| n.1)
            .collect())
    }
}

#[test]
fn from_an_unknown_state_everything_is_sent() {
    let mut desk = desk(Model::Full);
    let left = Known::Left {
        dark: false,
        connectors: vec![],
        planes: vec![],
    };
    desk.now[0].1 = left;
    let sent = desk
        .plan(Way::Modeset, &[], |lit| lit.layers.truncate(1))
        .expect("it can be");
    // These have no lasting value, or keep the one they have.
    let alone = [
        "GAMMA_LUT_SIZE",
        "IN_FENCE_FD",
        "FB_DAMAGE_CLIPS",
        "max bpc",
        "zpos",
    ];
    for name in Model::used().iter().flatten() {
        assert_ne!(
            sent.iter().any(|s| s == name),
            alone.contains(name),
            "{name}"
        );
    }
    let mut repeated = sent.clone();
    repeated.sort();
    repeated.dedup();
    // CRTC_ID is a property of the connector and of the plane.
    assert_eq!(repeated.len() + 1, sent.len());
}

#[test]
fn the_most_bits_for_a_colour_change_only_with_a_mode() {
    let mut desk = desk(Model::Full);
    let deep = |lit: &mut Lit| lit.signal.max_bpc = Some(10);
    assert_eq!(desk.plan(Way::Flip, &[], deep), Err(Refusal::NeedsModeset));
    let sent = desk.plan(Way::Modeset, &[], deep).expect("with a mode");
    assert!(sent.contains(&"MODE_ID".to_owned()) && sent.contains(&"max bpc".to_owned()));
}

#[test]
fn a_mode_set_of_the_same_state_trains_the_link_again() {
    let mut desk = desk(Model::Full);
    let sent = desk
        .plan(Way::Modeset, &[], |_| {})
        .expect("it is so already");
    assert_eq!(sent, ["ACTIVE", "MODE_ID", "CRTC_ID", "link-status"]);
}

#[test]
fn only_pictures_tear() {
    let mut desk = desk(Model::Full);
    let next = |lit: &mut Lit| lit.layers[0].picture = picture(220, Fourcc::Xrgb8888);
    assert_eq!(
        desk.plan(Way::Tear, &[], next).expect("a picture"),
        ["FB_ID"]
    );
    let changes: [fn(&mut Lit); 9] = [
        |lit| lit.vrr = true,
        |lit| lit.gamma = Gamma::Ramp(vec![].into()),
        |lit| lit.signal.hdr = Some(HDR),
        |lit| lit.signal.colors = SignalColors::Bt2020Rgb,
        |lit| lit.layers[0].crop.x = 1,
        |lit| lit.layers[0].place.x = 1,
        |lit| lit.layers[0].transform = OutputTransform::Rotate180,
        |lit| lit.layers[1].alpha = 1,
        |lit| lit.layers[1].picture = picture(221, Fourcc::Nv12),
    ];
    for (i, change) in changes.into_iter().enumerate() {
        assert_eq!(
            desk.plan(Way::Tear, &[], change),
            Err(Refusal::CannotTear),
            "{i}"
        );
        desk.plan(Way::Flip, &[], change).expect("with a refresh");
    }
}

#[test]
fn what_the_card_lacks_is_named() {
    let mut desk = desk(Model::Vkms);
    desk.plan(Way::Modeset, &[], |_| {})
        .expect("a plain picture");
    let mut lacks = |change: fn(&mut Lit)| {
        desk.plan(Way::Modeset, &[], change)
            .expect_err("it lacks it")
    };
    assert_eq!(
        lacks(|l| l.signal.hdr = Some(HDR)),
        Refusal::Lacks("HDR_OUTPUT_METADATA")
    );
    assert_eq!(
        lacks(|l| l.signal.colors = SignalColors::Bt2020Rgb),
        Refusal::Lacks("Colorspace")
    );
    assert_eq!(
        lacks(|l| l.signal.max_bpc = Some(8)),
        Refusal::Lacks("max bpc")
    );
    assert_eq!(lacks(|l| l.layers[1].alpha = 1), Refusal::Lacks("alpha"));
    assert_eq!(
        lacks(|l| l.connector = object(7)),
        Refusal::NoSuch("connector")
    );
    assert_eq!(
        lacks(|l| l.layers[1].plane = object(7)),
        Refusal::NoSuch("plane")
    );
}

#[test]
fn a_frame_asks_for_no_memory() {
    let mut desk = desk(Model::Full);
    let ready = File::open("/dev/null").expect("a file");
    let next = [230, 231].map(|id| {
        let mut lit = desk.lit.clone();
        lit.layers[0].picture = picture(id, Fourcc::Xrgb8888);
        OutputState::On(lit)
    });
    let updates = [Update {
        plane: desk.lit.layers[0].plane,
        ready: Some(ready.as_fd()),
        damage: &[[0, 0, 10, 10], [20, 20, 30, 30]],
    }];
    let Desk {
        now,
        card,
        request,
        screen,
        ..
    } = &mut desk;
    let mut frame = |state| {
        let wanted = [(*screen, state)];
        plan(now, &wanted, &updates, Way::Flip, false, card, request).expect("a flip");
    };
    // The first one makes the memory that the others use.
    assert_ne!(allocations(|| frame(&next[0])), 0);
    assert_eq!(
        allocations(|| (0..100).for_each(|i| frame(&next[i % 2]))),
        0
    );
    let sent = names(&desk.request, &desk.objects);
    let sent: Vec<_> = sent.iter().map(|s| s.1.as_str()).collect();
    assert_eq!(sent, ["FB_ID", "IN_FENCE_FD", "FB_DAMAGE_CLIPS"]);
}
