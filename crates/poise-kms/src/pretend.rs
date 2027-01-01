//! What tests pretend of a card, in front of a real one: HDR10 on the kernel's virtual card, which has
//! no such thing ([`PretendHdr`]), and modes that the hardware does not take ([`PretendRefusals`]).

use std::cell::RefCell;
use std::collections::HashMap;
use std::io;
use std::os::fd::OwnedFd;
use std::rc::Rc;

use drm::control::{AtomicCommitFlags as Flags, PlaneType, connector, crtc, framebuffer};
use poise_buffer::Dmabuf;
use rustix::io::Errno;

use crate::kernel::{Flip, Kernel};
use crate::ports::{About, Port};
use crate::properties::{Id, Kind, Objects, Property, named};
use crate::request::Request;

/// What a [`PretendHdr`] card says to HDR. It always takes SDR.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hdr {
    Accept,
    /// The kernel's test says no.
    RefuseTest,
    /// The test passes, and a frame is refused.
    RefuseFrame,
}

/// See the [module](self). What is pretended stays here, and the card gets the rest of each request.
pub struct PretendHdr<K> {
    card: K,
    answer: Hdr,
    /// The blobs that may be metadata, by their number.
    metadata: RefCell<HashMap<u64, Vec<u8>>>,
    /// By the connector and the property.
    set: RefCell<HashMap<(u32, Id), u64>>,
    /// What the metadata of each connector is set to. The card never hears of it, so it gives the
    /// blob's number to another one.
    kept: RefCell<HashMap<u32, Vec<u8>>>,
}

const METADATA: Id = u32::MAX - 1;
const COLORS: Id = u32::MAX;
/// With the connector it is the number of what is kept. The kernel's have 32 bits.
const KEPT: u64 = 1 << 32;

impl<K: Kernel> PretendHdr<K> {
    pub fn new(card: K, answer: Hdr) -> Self {
        Self {
            card,
            answer,
            metadata: RefCell::default(),
            set: RefCell::default(),
            kept: RefCell::default(),
        }
    }
}

impl<K: Kernel> Kernel for PretendHdr<K> {
    fn objects(&self) -> io::Result<Objects> {
        let mut objects = self.card.objects()?;
        let set = self.set.borrow();
        for (connector, all) in &mut objects.connectors {
            let value = |id| set.get(&(u32::from(*connector), id)).copied().unwrap_or(0);
            let colors = [("Default", 0), ("BT2020_RGB", 9)];
            let colors = colors.map(|(name, value)| (name.to_owned(), value));
            let pretended = [
                (METADATA, "HDR_OUTPUT_METADATA", Kind::Blob),
                (COLORS, "Colorspace", Kind::Enum(colors.into())),
            ];
            all.retain(|p| pretended.iter().all(|(_, name, _)| p.name != *name));
            all.extend(pretended.map(|(id, name, kind)| Property {
                id,
                name: name.to_owned(),
                kind,
                value: value(id),
            }));
        }
        Ok(objects)
    }

    fn about(&self) -> About {
        self.card.about()
    }

    fn port(&self, id: connector::Handle, look: bool) -> io::Result<Port> {
        self.card.port(id, look)
    }

    fn old_gamma_steps(&self, screen: crtc::Handle) -> u32 {
        self.card.old_gamma_steps(screen)
    }

    fn pointer_picture(&self, size: (u32, u32), argb: &[u8]) -> io::Result<Dmabuf> {
        self.card.pointer_picture(size, argb)
    }

    fn news(&self) -> io::Result<OwnedFd> {
        self.card.news()
    }

    fn create_blob(&self, data: &[u8]) -> io::Result<u64> {
        let id = self.card.create_blob(data)?;
        if data.len() == 32 {
            self.metadata.borrow_mut().insert(id, data.to_vec());
        }
        Ok(id)
    }

    fn destroy_blob(&self, id: u64) -> io::Result<()> {
        self.metadata.borrow_mut().remove(&id);
        self.card.destroy_blob(id)
    }

    fn blob(&self, id: u64) -> io::Result<Vec<u8>> {
        if id & KEPT == 0 {
            return self.card.blob(id);
        }
        let kept = self.kept.borrow().get(&(id as u32)).cloned();
        kept.ok_or_else(|| Errno::NOENT.into())
    }

    fn add_framebuffer(&self, buffer: &Dmabuf, opaque: bool) -> io::Result<framebuffer::Handle> {
        self.card.add_framebuffer(buffer, opaque)
    }

    fn remove_framebuffer(&self, id: framebuffer::Handle) -> io::Result<()> {
        self.card.remove_framebuffer(id)
    }

    fn framebuffers(&self) -> io::Result<Vec<framebuffer::Handle>> {
        self.card.framebuffers()
    }

    fn close_framebuffer(&self, id: framebuffer::Handle) -> io::Result<()> {
        self.card.close_framebuffer(id)
    }

    fn commit(&self, request: &Request, flags: Flags, number: u64) -> io::Result<()> {
        let (mut rest, mut pretended) = (Request::default(), Vec::new());
        let mut from = 0;
        for (object, count) in request.objects.iter().zip(&request.counts) {
            let to = from + *count as usize;
            for i in from..to {
                let (property, value) = (request.properties[i], request.values[i]);
                if matches!(property, METADATA | COLORS) {
                    pretended.push(((*object, property), value));
                } else {
                    rest.set_raw(*object, property, value);
                }
            }
            from = to;
        }
        let test = flags.contains(Flags::TEST_ONLY);
        let hdr = pretended
            .iter()
            .any(|((_, id), v)| *id == METADATA && *v != 0);
        let refused = match self.answer {
            Hdr::Accept => false,
            Hdr::RefuseTest => test,
            Hdr::RefuseFrame => !test,
        };
        if hdr && refused {
            return Err(Errno::INVAL.into());
        }
        // The kernel has no answer to a request for nothing.
        if !rest.is_empty() {
            self.card.commit(&rest, flags, number)?;
        }
        if test {
            return Ok(());
        }
        for ((connector, property), mut value) in pretended {
            if property == METADATA && value != 0 {
                let metadata = self.metadata.borrow().get(&value).cloned();
                let metadata = metadata.ok_or(Errno::INVAL)?;
                self.kept.borrow_mut().insert(connector, metadata);
                value = KEPT | u64::from(connector);
            }
            self.set.borrow_mut().insert((connector, property), value);
        }
        Ok(())
    }

    fn flips(&self, out: &mut Vec<Flip>) -> io::Result<()> {
        self.card.flips(out)
    }
}

/// Which modes a screen seems not to take: those with more pixels than `largest`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefuseModes {
    pub largest: (u32, u32),
    pub when: When,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    /// The kernel's test says no.
    Test,
    /// The test passes and the frame is refused, as when screens share too little bandwidth.
    Frame,
    /// The same, until a frame comes in another buffer than the first.
    FirstBuffer,
}

/// What a [`PretendRefusals`] card refuses, for whoever runs the test.
#[derive(Debug, Clone, Default)]
pub struct Refusals(Rc<RefCell<HashMap<u32, Refusing>>>);

#[derive(Debug)]
struct Refusing {
    modes: RefuseModes,
    /// The main buffer of the first frame that was refused. `Some(0)`: it is gone.
    first: Option<u64>,
}

impl Refusals {
    /// From now on, for `screen`. The same again changes nothing.
    pub fn set(&self, screen: crtc::Handle, modes: Option<RefuseModes>) {
        let (mut all, screen) = (self.0.borrow_mut(), u32::from(screen));
        match modes {
            Some(modes) if all.get(&screen).is_some_and(|now| now.modes == modes) => {}
            Some(modes) => {
                all.insert(screen, Refusing { modes, first: None });
            }
            None => {
                all.remove(&screen);
            }
        }
    }
}

/// See [`RefuseModes`]. A frame that sets no mode always passes.
pub struct PretendRefusals<K> {
    card: K,
    refusals: Refusals,
    /// How many pixels each mode has, by the number of its blob.
    modes: RefCell<HashMap<u64, u64>>,
    /// The properties with a screen's mode and a layer's picture, and the main layers.
    names: RefCell<(Option<Id>, Option<Id>, Vec<u32>)>,
}

impl<K: Kernel> PretendRefusals<K> {
    pub fn new(card: K, refusals: Refusals) -> Self {
        Self {
            card,
            refusals,
            modes: RefCell::default(),
            names: RefCell::default(),
        }
    }

    fn refuses(&self, request: &Request, test: bool) -> Option<Errno> {
        let names = self.names.borrow();
        let (mode, picture, main) = &*names;
        let mut refusals = self.refusals.0.borrow_mut();
        let mut set = Vec::new();
        let mut values = request.properties.iter().copied().zip(&request.values);
        for (object, count) in request.objects.iter().zip(&request.counts) {
            set.extend(
                values
                    .by_ref()
                    .take(*count as usize)
                    .map(|(p, v)| (*object, p, *v)),
            );
        }
        let shown = set
            .iter()
            .find(|(object, property, _)| Some(*property) == *picture && main.contains(object));
        let shown = shown.map_or(0, |s| s.2);
        for (screen, property, value) in &set {
            if Some(*property) != *mode {
                continue;
            }
            let pixels = self.modes.borrow().get(value).copied().unwrap_or(0);
            let Some(refusing) = refusals.get_mut(screen) else {
                continue;
            };
            let (width, height) = refusing.modes.largest;
            if pixels <= u64::from(width) * u64::from(height) {
                continue;
            }
            match refusing.modes.when {
                When::Test if test => return Some(Errno::INVAL),
                When::Frame if !test => return Some(Errno::NOSPC),
                When::FirstBuffer if !test && *refusing.first.get_or_insert(shown) == shown => {
                    return Some(Errno::NOSPC);
                }
                _ => {}
            }
        }
        None
    }
}

impl<K: Kernel> Kernel for PretendRefusals<K> {
    fn objects(&self) -> io::Result<Objects> {
        let objects = self.card.objects()?;
        let id = |all: Option<&Vec<Property>>, name| Some(named(all?, name)?.id);
        let planes = &objects.planes;
        let main = planes.iter().filter(|p| p.0.kind == PlaneType::Primary);
        *self.names.borrow_mut() = (
            id(objects.crtcs.first().map(|c| &c.1), "MODE_ID"),
            id(planes.first().map(|p| &p.1), "FB_ID"),
            main.map(|p| u32::from(p.0.id)).collect(),
        );
        Ok(objects)
    }

    fn about(&self) -> About {
        self.card.about()
    }

    fn port(&self, id: connector::Handle, look: bool) -> io::Result<Port> {
        self.card.port(id, look)
    }

    fn old_gamma_steps(&self, screen: crtc::Handle) -> u32 {
        self.card.old_gamma_steps(screen)
    }

    fn pointer_picture(&self, size: (u32, u32), argb: &[u8]) -> io::Result<Dmabuf> {
        self.card.pointer_picture(size, argb)
    }

    fn news(&self) -> io::Result<OwnedFd> {
        self.card.news()
    }

    fn create_blob(&self, data: &[u8]) -> io::Result<u64> {
        let id = self.card.create_blob(data)?;
        if let Some(pixels) = mode_pixels(data) {
            self.modes.borrow_mut().insert(id, pixels);
        }
        Ok(id)
    }

    fn destroy_blob(&self, id: u64) -> io::Result<()> {
        self.modes.borrow_mut().remove(&id);
        self.card.destroy_blob(id)
    }

    fn blob(&self, id: u64) -> io::Result<Vec<u8>> {
        self.card.blob(id)
    }

    fn add_framebuffer(&self, buffer: &Dmabuf, opaque: bool) -> io::Result<framebuffer::Handle> {
        self.card.add_framebuffer(buffer, opaque)
    }

    fn remove_framebuffer(&self, id: framebuffer::Handle) -> io::Result<()> {
        // The next buffer may get its number.
        for refusing in self.refusals.0.borrow_mut().values_mut() {
            if refusing.first == Some(u32::from(id).into()) {
                refusing.first = Some(0);
            }
        }
        self.card.remove_framebuffer(id)
    }

    fn framebuffers(&self) -> io::Result<Vec<framebuffer::Handle>> {
        self.card.framebuffers()
    }

    fn close_framebuffer(&self, id: framebuffer::Handle) -> io::Result<()> {
        self.card.close_framebuffer(id)
    }

    fn commit(&self, request: &Request, flags: Flags, number: u64) -> io::Result<()> {
        match self.refuses(request, flags.contains(Flags::TEST_ONLY)) {
            Some(errno) => Err(errno.into()),
            None => self.card.commit(request, flags, number),
        }
    }

    fn flips(&self, out: &mut Vec<Flip>) -> io::Result<()> {
        self.card.flips(out)
    }
}

/// Of a `drm_mode_modeinfo`: after the clock, with four more numbers between width and height.
fn mode_pixels(data: &[u8]) -> Option<u64> {
    if data.len() != size_of::<drm_ffi::drm_mode_modeinfo>() {
        return None;
    }
    let at = |from: usize| {
        Some(u64::from(u16::from_ne_bytes([
            *data.get(from)?,
            *data.get(from + 1)?,
        ])))
    };
    Some(at(4)? * at(14)?)
}
