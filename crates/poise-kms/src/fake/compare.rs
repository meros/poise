//! Asks a real card and a [`FakeCard`] the same questions. Where they differ, the fake is wrong.
//!
//! Made for the kernel's virtual card: it lights screens, so never call it with one that somebody
//! looks at. `dev/run-vkms.sh` does, through `kms-check`.

use std::fs::File;
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use drm::Device as _;
use drm::buffer::Buffer as _;
use drm::control::{
    AtomicCommitFlags as Flags, Device as _, Mode, PlaneType, connector, crtc, plane,
};
use poise_buffer::dmabuf::{DmabufFlags, Plane as BufferPlane};
use poise_buffer::{CardFile, Dmabuf, Format, Fourcc, Modifier};
use rustix::io::Errno;

use super::{FakeCard, Model};
use crate::kernel::{Flip, Kernel};
use crate::properties::{Objects, Property, named};
use crate::request::{Request, mode_bytes};
use crate::{Card, Crop, DrmCard, End, Gamma, Layer, Lit, OutputState, Place, Way};

/// What differs between the card at `path` and [`Model::Vkms`], a line for each.
///
/// # Errors
///
/// It is no virtual card, or somebody else has it.
///
/// # Panics
///
/// The card has less than two screens, or one without a primary plane.
pub fn run(path: &Path) -> io::Result<Vec<String>> {
    let open = || -> io::Result<CardFile> {
        let file = File::options().read(true).write(true).open(path)?;
        Ok(CardFile::new(file.into()))
    };
    // The first one may set modes. Buffers come from the other, as the kernel gives one number to a
    // buffer that is made and imported on the same file.
    let [file, memory] = [open()?, open()?];
    if file.get_driver()?.name() != "vkms" {
        return Err(io::Error::other("this is no virtual card"));
    }
    let real = DrmCard::new(file.clone())?;
    let fake = FakeCard::new(Model::Vkms);
    let mut differences = properties(&real.objects()?, &fake.objects()?);
    let buffers = [dumb(&memory)?, dumb(&memory)?];
    differences.extend(answers(&real, &fake, &buffers)?);
    differences.extend(through_card(real, &buffers)?);
    differences.extend(taken_over(&file, &buffers)?);
    Ok(differences)
}

pub(super) const SIZE: (u16, u16) = (1024, 768);

/// 1024x768 at 60 Hz, as VESA has it.
pub(super) fn mode() -> Mode {
    drm_ffi::drm_mode_modeinfo {
        clock: 65_000,
        hdisplay: SIZE.0,
        hsync_start: 1048,
        hsync_end: 1184,
        htotal: 1344,
        vdisplay: SIZE.1,
        vsync_start: 771,
        vsync_end: 777,
        vtotal: 806,
        vrefresh: 60,
        ..Default::default()
    }
    .into()
}

fn dumb(card: &CardFile) -> io::Result<Dmabuf> {
    let size = (SIZE.0.into(), SIZE.1.into());
    let buffer = card.create_dumb_buffer(size, Fourcc::Xrgb8888, 32)?;
    let plane = card.buffer_to_prime_fd(buffer.handle(), drm::CLOEXEC | drm::RDWR);
    let stride = buffer.pitch();
    card.destroy_dumb_buffer(buffer)?;
    let planes = vec![BufferPlane {
        fd: plane?,
        offset: 0,
        stride,
    }];
    let format = Format {
        code: Fourcc::Xrgb8888,
        modifier: Modifier::Linear,
    };
    Dmabuf::new(planes, size, format, DmabufFlags::empty(), None)
}

/// The properties that Poise uses must be there on both or on neither, and take the same values.
fn properties(real: &Objects, fake: &Objects) -> Vec<String> {
    let [crtc, connector, plane] = Model::used();
    let mut out = Vec::new();
    let mut same = |what: &str, used: &[&str], real: &[Property], fake: &[Property]| {
        for name in used {
            let [real, fake] = [real, fake].map(|all| named(all, name).map(|p| &p.kind));
            if real != fake {
                out.push(format!("{what} {name}: {real:?} for {fake:?}"));
            }
        }
    };
    for (_, all) in &real.crtcs {
        same("crtc", &crtc, all, &fake.crtcs[0].1);
    }
    for (_, all) in &real.connectors {
        same("connector", &connector, all, &fake.connectors[0].1);
    }
    for (of, all) in &real.planes {
        let like = fake.planes.iter().find(|p| p.0.kind == of.kind);
        let like = like.map_or(&[][..], |p| &p.1);
        same(&format!("{:?} plane", of.kind), &plane, all, like);
    }
    out
}

/// One of the two cards, with the numbers that its objects have.
struct Side<'a> {
    kernel: &'a dyn Kernel,
    objects: Objects,
    pictures: [u32; 2],
    mode: u64,
}

impl Side<'_> {
    fn primary(&self, screen: usize) -> u32 {
        let crtc = self.objects.crtcs[screen].0;
        let mut planes = self.objects.planes.iter();
        let own = planes.find(|p| p.0.kind == PlaneType::Primary && p.0.crtcs.contains(&crtc));
        own.expect("each screen has a primary plane").0.id.into()
    }

    fn number(&self, of: Value) -> u64 {
        match of {
            Value::Is(value) => value,
            Value::Mode => self.mode,
            Value::Picture(i) => self.pictures[i].into(),
            Value::Screen(i) => u32::from(self.objects.crtcs[i].0).into(),
        }
    }

    fn ask(&self, sets: &[Set], flags: Flags, number: u64) -> io::Result<()> {
        let mut request = Request::default();
        for &(object, name, value) in sets {
            let (id, all): (drm::control::RawResourceHandle, _) = match object {
                Object::Crtc(i) => (self.objects.crtcs[i].0.into(), &self.objects.crtcs[i].1),
                Object::Connector(i) => {
                    let connector = &self.objects.connectors[i];
                    (connector.0.into(), &connector.1)
                }
                Object::Primary(i) => {
                    let id = self.primary(i);
                    let mut planes = self.objects.planes.iter();
                    let plane = planes
                        .find(|p| u32::from(p.0.id) == id)
                        .expect("it was found");
                    (plane.0.id.into(), &plane.1)
                }
                Object::None => (super::object(9_999), &self.objects.planes[0].1),
            };
            // A property of another kind of object, where the object has none of this name.
            let elsewhere = || named(&self.objects.planes[0].1, name);
            let property = named(all, name).or_else(elsewhere).expect("a known name");
            request.set(id, property.id, self.number(value));
        }
        self.kernel.commit(&request, flags, number)
    }
}

#[derive(Clone, Copy)]
enum Object {
    Crtc(usize),
    Connector(usize),
    Primary(usize),
    None,
}

#[derive(Clone, Copy)]
enum Value {
    Is(u64),
    Mode,
    Picture(usize),
    Screen(usize),
}

type Set = (Object, &'static str, Value);

/// Same questions, and what each of the two said that the other did not.
#[allow(clippy::too_many_lines)]
fn answers(real: &DrmCard, fake: &FakeCard, buffers: &[Dmabuf; 2]) -> io::Result<Vec<String>> {
    use Object::{Connector, Crtc, None as Nothing, Primary};
    use Value::{Is, Mode as TheMode, Picture, Screen};

    fn side<'a>(kernel: &'a dyn Kernel, buffers: &[Dmabuf; 2]) -> io::Result<Side<'a>> {
        let mode = kernel.create_blob(&mode_bytes(mode()))?;
        let [one, two] = buffers.each_ref().map(|b| kernel.add_framebuffer(b, true));
        Ok(Side {
            objects: kernel.objects()?,
            pictures: [one?.into(), two?.into()],
            mode,
            kernel,
        })
    }
    let sides = [side(real, buffers)?, side(fake, buffers)?];

    let (width, height) = (u64::from(SIZE.0), u64::from(SIZE.1));
    let on = |i: usize, picture: usize| {
        vec![
            (Crtc(i), "ACTIVE", Is(1)),
            (Crtc(i), "MODE_ID", TheMode),
            (Connector(i), "CRTC_ID", Screen(i)),
            (Primary(i), "FB_ID", Picture(picture)),
            (Primary(i), "CRTC_ID", Screen(i)),
            (Primary(i), "SRC_X", Is(0)),
            (Primary(i), "SRC_Y", Is(0)),
            (Primary(i), "SRC_W", Is(width << 16)),
            (Primary(i), "SRC_H", Is(height << 16)),
            (Primary(i), "CRTC_X", Is(0)),
            (Primary(i), "CRTC_Y", Is(0)),
            (Primary(i), "CRTC_W", Is(width)),
            (Primary(i), "CRTC_H", Is(height)),
        ]
    };
    let off = |i: usize| {
        vec![
            (Crtc(i), "ACTIVE", Is(0)),
            (Crtc(i), "MODE_ID", Is(0)),
            (Connector(i), "CRTC_ID", Is(0)),
            (Primary(i), "FB_ID", Is(0)),
            (Primary(i), "CRTC_ID", Is(0)),
        ]
    };
    let show = |i: usize, picture| vec![(Primary(i), "FB_ID", Picture(picture))];
    let set = |object, name, value| vec![(object, name, value)];

    let test = Flags::TEST_ONLY;
    let modeset = Flags::ALLOW_MODESET;
    let told = Flags::PAGE_FLIP_EVENT;
    let flip = told | Flags::NONBLOCK;
    let both = |a: Vec<Set>, b: Vec<Set>| [a, b].concat();
    // In this order: each finds the card as the ones before left it. No wait after the first half
    // of a pair.
    let questions: Vec<(&str, Vec<Set>, Flags, bool)> = vec![
        ("all is off", both(off(0), off(1)), modeset, true),
        ("off again, and tell", off(0), modeset | told, true),
        ("a mode, without leave", on(0, 0), flip, true),
        ("a test that tells", on(0, 0), test | modeset | told, true),
        ("light one", on(0, 0), modeset | told, true),
        ("all of it again", on(0, 0), flip, true),
        ("nothing, and tell", vec![], flip, true),
        ("nothing", vec![], Flags::NONBLOCK, true),
        (
            "only that it is on",
            set(Crtc(0), "ACTIVE", Is(1)),
            flip,
            true,
        ),
        ("a flip", show(0, 1), flip, false),
        ("one more at once", show(0, 0), flip, false),
        ("a test meanwhile", show(0, 0), test, false),
        (
            "a test that does not wait",
            show(0, 0),
            test | Flags::NONBLOCK,
            false,
        ),
        ("one that waits", show(0, 0), told, true),
        ("light the other", on(1, 1), modeset | told, true),
        ("both", both(show(0, 1), show(1, 0)), flip, true),
        (
            "both connectors on one",
            set(Connector(1), "CRTC_ID", Screen(0)),
            test | modeset,
            true,
        ),
        (
            "a screen without its connector",
            set(Connector(1), "CRTC_ID", Is(0)),
            test | modeset,
            true,
        ),
        (
            "on without a mode",
            set(Crtc(0), "MODE_ID", Is(0)),
            test | modeset,
            true,
        ),
        (
            "asleep",
            set(Crtc(0), "ACTIVE", Is(0)),
            test | modeset,
            true,
        ),
        (
            "a picture on no screen",
            set(Primary(0), "CRTC_ID", Is(0)),
            test,
            true,
        ),
        (
            "a plane of the other",
            set(Primary(0), "CRTC_ID", Screen(1)),
            test,
            true,
        ),
        (
            "more than the picture",
            set(Primary(0), "SRC_W", Is((width + 1) << 16)),
            test,
            true,
        ),
        (
            "no such picture",
            set(Primary(0), "FB_ID", Is(9_999)),
            test,
            true,
        ),
        (
            "no such object",
            set(Nothing, "FB_ID", Picture(0)),
            test,
            true,
        ),
        (
            "a property of others",
            set(Crtc(0), "SRC_X", Is(0)),
            test,
            true,
        ),
        ("a range's end", set(Crtc(0), "ACTIVE", Is(2)), test, true),
        (
            "no such mode",
            set(Crtc(0), "MODE_ID", Is(9_999)),
            test | modeset,
            true,
        ),
        (
            "a mode as gamma",
            set(Crtc(0), "GAMMA_LUT", TheMode),
            test,
            true,
        ),
        ("not turned", set(Primary(0), "rotation", Is(1)), test, true),
        (
            "turned no way",
            set(Primary(0), "rotation", Is(1 << 4)),
            test,
            true,
        ),
        (
            "turned two ways",
            set(Primary(0), "rotation", Is(3)),
            test,
            true,
        ),
        (
            "mirrored",
            set(Primary(0), "rotation", Is(1 | 1 << 4)),
            test,
            true,
        ),
        (
            "no such range",
            set(Primary(0), "COLOR_RANGE", Is(7)),
            test,
            true,
        ),
        (
            "a good link",
            set(Connector(0), "link-status", Is(0)),
            test,
            true,
        ),
        (
            "no such link",
            set(Connector(0), "link-status", Is(7)),
            test,
            true,
        ),
        ("off while a flip is under way", show(0, 0), flip, false),
        ("off", off(0), modeset, true),
        (
            "both off, and tell of one",
            both(off(0), off(1)),
            modeset | told,
            true,
        ),
    ];
    let mut differences = Vec::new();
    let mut told_of = [0, 0];
    for (number, (what, sets, flags, wait)) in (1..).zip(&questions) {
        let answers = sides.each_ref().map(|side| {
            let answer = side.ask(sets, *flags, number);
            answer.err().and_then(|err| Errno::from_io_error(&err))
        });
        if answers[0] != answers[1] {
            differences.push(format!("{what}: {:?} for {:?}", answers[0], answers[1]));
        }
        if !wait {
            continue;
        }
        fake.advance(Duration::from_millis(50));
        let mut expected = Vec::new();
        fake.flips(&mut expected)?;
        let got = wait_for_flips(real, expected.len())?;
        let plain = |flips: &[Flip], side: &Side<'_>| {
            let of = |f: &Flip| side.objects.crtcs.iter().position(|c| c.0 == f.crtc);
            let mut all: Vec<_> = flips.iter().map(|f| (f.number, of(f))).collect();
            all.sort_unstable();
            all
        };
        let [got, expected] = [plain(&got, &sides[0]), plain(&expected, &sides[1])];
        if got != expected {
            differences.push(format!("{what}, flips: {got:?} for {expected:?}"));
        }
        told_of[0] += got.len();
        told_of[1] += expected.len();
    }
    if told_of[1] == 0 {
        differences.push("no flip was compared".to_owned());
    }
    for side in &sides {
        side.kernel.destroy_blob(side.mode)?;
        for picture in side.pictures {
            side.kernel.remove_framebuffer(super::object(picture))?;
        }
    }
    Ok(differences)
}

/// At least so many, and all that come soon after.
fn wait_for_flips(real: &DrmCard, count: usize) -> io::Result<Vec<Flip>> {
    let mut flips = Vec::new();
    let limit = Instant::now() + Duration::from_secs(2);
    while flips.len() < count && Instant::now() < limit {
        std::thread::sleep(Duration::from_millis(2));
        real.flips(&mut flips)?;
    }
    real.flips(&mut flips)?;
    Ok(flips)
}

/// What the card does on the way of Poise itself: a screen lit, flipped, and its buffer let go.
fn through_card(real: DrmCard, buffers: &[Dmabuf; 2]) -> io::Result<Vec<String>> {
    let mut card = Card::new(Box::new(real))?;
    let crtc = card.screens().next().ok_or(Errno::NXIO)?;
    let connector = card.connectors().next().ok_or(Errno::NXIO)?;
    let plane = primary(&card, crtc).ok_or(Errno::NXIO)?;
    let mut wrong = Vec::new();
    for (i, buffer) in buffers.iter().chain(buffers).enumerate() {
        let state = whole_screen(connector, plane, card.framebuffer(buffer, true)?);
        let way = if i == 0 { Way::Modeset } else { Way::Flip };
        for answer in [
            card.test(&[(crtc, &state)], &[], way).err(),
            card.commit(&[(crtc, &state)], &[], way).err(),
        ] {
            wrong.extend(answer.map(|err| format!("frame {i}: {err}")));
        }
        let mut results = Vec::new();
        let limit = Instant::now() + Duration::from_secs(2);
        while card.is_pending(crtc) && Instant::now() < limit {
            std::thread::sleep(Duration::from_millis(2));
            card.results(&mut results)?;
        }
        let said = |end| {
            matches!(
                end,
                End::Shown {
                    at: Some(_),
                    sequence: Some(_)
                }
            )
        };
        if results.len() != 1 || !said(results[0].end) {
            wrong.push(format!("frame {i} ended in {results:?}"));
        }
    }
    let off = OutputState::Off;
    let dark = card.commit(&[(crtc, &off)], &[], Way::Modeset);
    wrong.extend(dark.err().map(|err| format!("dark: {err}")));
    Ok(wrong)
}

/// A second Poise on the same open file: the picture stays until it shows one, without a mode set.
fn taken_over(file: &CardFile, buffers: &[Dmabuf; 2]) -> io::Result<Vec<String>> {
    let kernel = || DrmCard::new(file.clone());
    let mut first = Card::new(Box::new(kernel()?))?;
    let crtc = first.screens().next().ok_or(Errno::NXIO)?;
    let connector = first.connectors().next().ok_or(Errno::NXIO)?;
    let plane = primary(&first, crtc).ok_or(Errno::NXIO)?;
    let show = |card: &mut Card, buffer, way| -> io::Result<Option<String>> {
        let state = whole_screen(connector, plane, card.framebuffer(buffer, true)?);
        let answer = card.commit(&[(crtc, &state)], &[], way);
        Ok(answer.err().map(|err| format!("takeover, {way:?}: {err}")))
    };
    let mut wrong = Vec::new();
    wrong.extend(show(&mut first, &buffers[0], Way::Modeset)?);
    drop(first);
    let on_screen = || -> io::Result<Option<u64>> {
        let objects = kernel()?.objects()?;
        let shown = objects.planes.iter().find(|p| p.0.id == plane);
        Ok(shown.and_then(|p| named(&p.1, "FB_ID")).map(|p| p.value))
    };
    let before = on_screen()?;
    // Those of the cards before, too.
    let all = kernel()?.framebuffers()?.len();
    // Its flip is done by then, and nobody reads it.
    std::thread::sleep(Duration::from_millis(50));
    let (mut next, left) = Card::taking_over(Box::new(kernel()?))?;
    if (left.closed, left.removed, left.flips) != (all, 0, 1) {
        wrong.push(format!("takeover of {all}: {left:?}"));
    }
    if !kernel()?.framebuffers()?.is_empty() {
        wrong.push("takeover: a framebuffer is still there".to_owned());
    }
    let after = on_screen()?;
    if before != after || matches!(after, None | Some(0)) {
        wrong.push(format!(
            "takeover: the screen shows {after:?} for {before:?}"
        ));
    }
    wrong.extend(show(&mut next, &buffers[1], Way::Flip)?);
    let dark = next.commit(&[(crtc, &OutputState::Off)], &[], Way::Modeset);
    wrong.extend(dark.err().map(|err| format!("takeover, dark: {err}")));
    Ok(wrong)
}

pub(super) fn primary(card: &Card, crtc: crtc::Handle) -> Option<plane::Handle> {
    let mut planes = card.planes();
    let own = planes.find(|p| p.kind == PlaneType::Primary && p.crtcs.contains(&crtc));
    own.map(|p| p.id)
}

pub(super) fn whole_screen(
    connector: connector::Handle,
    plane: plane::Handle,
    picture: crate::Framebuffer,
) -> OutputState {
    let (width, height) = (SIZE.0.into(), SIZE.1.into());
    OutputState::On(Lit {
        mode: mode(),
        connector,
        vrr: false,
        gamma: Gamma::Off,
        signal: Default::default(),
        layers: vec![Layer {
            plane,
            picture,
            crop: Crop::whole((width, height)),
            place: Place {
                x: 0,
                y: 0,
                width,
                height,
            },
            transform: Default::default(),
            alpha: u16::MAX,
            coding: Default::default(),
        }],
    })
}
