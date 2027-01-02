//! Reads what apps have drawn on the card, for a renderer on the processor.
//!
//! The card's driver copies the picture to plain memory, whatever layout it has. That takes a few
//! milliseconds for a whole screen, where the processor reads the card's own memory at under 50 MB a
//! second. So the windows stay when software takes over while Poise runs, although no app was told.

use std::io;

use poise_buffer::dmabuf::Plane;
use poise_buffer::{
    Dmabuf, Format, Fourcc, GbmAllocator, GbmBuffer, GbmBufferFlags, GbmDevice, Modifier,
};
use poise_math::YuvCoding;

use crate::backend::RenderError;
use crate::renderer::{Pixels, Renderer};

/// See the [module](self).
pub struct CardReader(GbmDevice);

impl CardReader {
    /// `None` when the driver of `card` copies nothing: then no app can show a picture that is on the
    /// card.
    #[must_use]
    pub fn new(card: GbmDevice) -> Option<Self> {
        use poise_buffer::Allocator as _;
        let size = (64, 64);
        let buffer = GbmAllocator::new(card.clone(), GbmBufferFlags::RENDERING)
            .create_buffer(size, Fourcc::Xrgb8888, &[Modifier::Invalid])
            .and_then(|buffer| buffer.export())
            .ok()?;
        let this = Self(card);
        this.read(&buffer, |_, _| ()).ok()?;
        Some(this)
    }

    /// Whether [`Self::give`] knows what to do with a format.
    #[must_use]
    pub fn knows(code: Fourcc) -> bool {
        is_rgb(code) || video(code).is_some()
    }

    /// Gives `renderer` the picture in `dmabuf` under `id`. The app must be done with it.
    ///
    /// # Errors
    ///
    /// The card or the renderer cannot read it.
    pub fn give(
        &self,
        renderer: &mut (impl Renderer + ?Sized),
        id: u64,
        dmabuf: &Dmabuf,
        coding: YuvCoding,
        opaque: bool,
    ) -> Result<(), RenderError> {
        let refuse = |e: io::Error| {
            let Format { code, modifier } = dmabuf.format();
            RenderError::Backend(format!(
                "the card does not read a dmabuf {code} with modifier {:#x}: {e}",
                u64::from(modifier)
            ))
        };
        let (size, code) = (dmabuf.size(), dmabuf.format().code);
        if let Some(parts) = video(code) {
            let rgba = self.video(dmabuf, parts, coding).map_err(refuse)?;
            return renderer.upload(id, &Pixels::rgba(size, &rgba), &[], true);
        }
        if !is_rgb(code) {
            return Err(refuse(io::Error::other(
                "a format that Poise does not know",
            )));
        }
        self.read(dmabuf, |bytes, stride| {
            let pixels = Pixels {
                fourcc: code,
                size,
                stride,
                bytes,
            };
            renderer.upload(id, &pixels, &[], opaque)
        })
        .map_err(refuse)?
    }

    /// The bytes of a picture in one part, and how many there are from row to row.
    fn read<T>(&self, dmabuf: &Dmabuf, read: impl FnOnce(&[u8], usize) -> T) -> io::Result<T> {
        let (width, height) = dmabuf.size();
        let buffer = GbmBuffer::import(&self.0, dmabuf, GbmBufferFlags::empty())?;
        buffer.map(0, 0, width, height, |mapped| {
            read(mapped.buffer(), mapped.stride() as usize)
        })
    }

    /// A video's picture as RGBA, in eight bits.
    fn video(
        &self,
        dmabuf: &Dmabuf,
        Video { parts, bytes }: Video,
        coding: YuvCoding,
    ) -> io::Result<Vec<u8>> {
        let planes = dmabuf.planes();
        let (width, height) = dmabuf.size();
        let Format { modifier, .. } = dmabuf.format();
        // Compression data would be in planes of its own.
        let [light, colour] = planes else {
            return Err(io::Error::other("a video with more than two planes"));
        };
        let part = |plane: &Plane, code, size| {
            let plane = Plane {
                fd: plane.fd.try_clone()?,
                ..*plane
            };
            let none = poise_buffer::dmabuf::DmabufFlags::empty();
            Dmabuf::new(vec![plane], size, Format { code, modifier }, none, None)
        };
        let light = part(light, parts[0], (width, height))?;
        let colour = part(colour, parts[1], (width.div_ceil(2), height.div_ceil(2)))?;
        let m = coding.to_rgb();
        let mut out = Vec::with_capacity(width as usize * height as usize * 4);
        self.read(&light, |light, light_stride| {
            self.read(&colour, |colour, colour_stride| {
                // The upper byte of a wide channel.
                let high = bytes - 1;
                for y in 0..height as usize {
                    let light = &light[y * light_stride..];
                    let colour = &colour[y / 2 * colour_stride..];
                    for x in 0..width as usize {
                        let at = x / 2 * 2 * bytes + high;
                        let [l, cb, cr] = [light[x * bytes + high], colour[at], colour[at + bytes]]
                            .map(|c| f32::from(c) / 255.0);
                        out.extend([0, 1, 2].map(|i| {
                            let c = m[i] * l + m[4 + i] * cb + m[8 + i] * cr + m[12 + i];
                            (c * 255.0 + 0.5) as u8
                        }));
                        out.push(255);
                    }
                }
            })
        })??;
        Ok(out)
    }
}

/// A video format: the formats of its brightness and its colour, and the bytes of a channel.
#[derive(Clone, Copy)]
struct Video {
    parts: [Fourcc; 2],
    bytes: usize,
}

fn video(code: Fourcc) -> Option<Video> {
    match code {
        Fourcc::Nv12 => Some(Video {
            parts: [Fourcc::R8, Fourcc::Gr88],
            bytes: 1,
        }),
        Fourcc::P010 => Some(Video {
            parts: [Fourcc::R16, Fourcc::Gr1616],
            bytes: 2,
        }),
        _ => None,
    }
}

/// Four bytes a pixel, as `wl_shm` has them too.
fn is_rgb(code: Fourcc) -> bool {
    matches!(
        code,
        Fourcc::Argb8888
            | Fourcc::Xrgb8888
            | Fourcc::Abgr8888
            | Fourcc::Xbgr8888
            | Fourcc::Argb2101010
            | Fourcc::Xrgb2101010
            | Fourcc::Abgr2101010
            | Fourcc::Xbgr2101010
    )
}
