//! A card whose screens seem to take HDR10, for the kernel's virtual card, which has no such thing.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io;

use drm::control::{AtomicCommitFlags as Flags, framebuffer};
use poise_buffer::Dmabuf;
use rustix::io::Errno;

use crate::kernel::{Flip, Kernel};
use crate::properties::{Id, Kind, Objects, Property};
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
