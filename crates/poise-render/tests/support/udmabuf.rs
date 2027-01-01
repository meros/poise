//! Buffers of clients and screens for tests: dmabufs in linear memory, which the software drivers
//! import too.
//!
//! They come from `/dev/udmabuf`. Where it cannot be opened (the Nix build sandbox) the tests that
//! need one say so and do nothing.

#![allow(dead_code)]

use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use poise_buffer::dmabuf::{DmabufFlags, Plane};
use poise_buffer::{Dmabuf, Format, Fourcc, Modifier};

/// Memory that is both mapped here and a dmabuf.
pub struct Memory {
    pub dmabuf: OwnedFd,
    map: *mut u8,
    pub len: usize,
}

impl Memory {
    /// `None` when this machine gives out no udmabufs.
    pub fn new(len: usize) -> Option<Self> {
        #[repr(C)]
        struct Create {
            memfd: u32,
            flags: u32,
            offset: u64,
            size: u64,
        }
        /// `UDMABUF_CREATE`: `_IOW('u', 0x42, 24 bytes)`.
        const CREATE: u32 = 0x4018_7542;
        let device = match File::options().write(true).open("/dev/udmabuf") {
            Ok(d) => d,
            Err(e) => {
                eprintln!("SKIPPED: no /dev/udmabuf: {e}");
                return None;
            }
        };
        let len = len.next_multiple_of(4096);
        // SAFETY: plain system calls, whose results are checked; the mapping is as long as the file.
        unsafe {
            let memfd = libc::memfd_create(
                c"poise-test".as_ptr(),
                libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
            );
            assert!(memfd >= 0);
            let memfd = OwnedFd::from_raw_fd(memfd);
            assert_eq!(libc::ftruncate(memfd.as_raw_fd(), len as i64), 0);
            let seal = libc::fcntl(memfd.as_raw_fd(), libc::F_ADD_SEALS, libc::F_SEAL_SHRINK);
            assert_eq!(seal, 0);
            let map = libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                memfd.as_raw_fd(),
                0,
            );
            assert_ne!(map, libc::MAP_FAILED);
            let create = Create {
                memfd: memfd.as_raw_fd() as u32,
                flags: 1,
                offset: 0,
                size: len as u64,
            };
            let fd = libc::ioctl(device.as_raw_fd(), CREATE as libc::Ioctl, &raw const create);
            assert!(fd >= 0, "udmabuf: {}", std::io::Error::last_os_error());
            Some(Self {
                dmabuf: OwnedFd::from_raw_fd(fd),
                map: map.cast(),
                len,
            })
        }
    }

    pub fn bytes(&self) -> &[u8] {
        // SAFETY: mapped for as long as `self`; the tests read once the GPU is done.
        unsafe { std::slice::from_raw_parts(self.map, self.len) }
    }

    pub fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: as above.
        unsafe { std::slice::from_raw_parts_mut(self.map, self.len) }
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        // SAFETY: mapped in `new`.
        unsafe { libc::munmap(self.map.cast(), self.len) };
    }
}

/// An image in one dmabuf.
pub struct Buffer {
    pub memory: Memory,
    pub size: (u32, u32),
    pub fourcc: Fourcc,
    /// Offset and stride.
    pub planes: Vec<(u32, u32)>,
}

impl Buffer {
    pub fn new(size: (u32, u32), fourcc: Fourcc) -> Option<Self> {
        let (w, h) = size;
        // Rows with a gap after them, as GPUs ask for.
        let stride = match fourcc {
            Fourcc::Nv12 => w,
            Fourcc::P010 => w * 2,
            _ => w * 4,
        }
        .next_multiple_of(256)
            + 256;
        let planes = match fourcc {
            Fourcc::Nv12 | Fourcc::P010 => vec![(0, stride), (stride * h, stride)],
            _ => vec![(0, stride)],
        };
        let rows = if planes.len() == 2 { h + h / 2 } else { h };
        Some(Self {
            memory: Memory::new((stride * rows) as usize)?,
            size,
            fourcc,
            planes,
        })
    }

    /// Fills it with `rgba` in its own format.
    pub fn write_rgb(&mut self, rgba: &[u8]) {
        let (w, stride) = (self.size.0 as usize, self.planes[0].1 as usize);
        let fourcc = self.fourcc;
        for (row, line) in rgba
            .chunks_exact(w * 4)
            .zip(self.memory.bytes_mut().chunks_exact_mut(stride))
        {
            for (p, out) in row.chunks_exact(4).zip(line.chunks_exact_mut(4)) {
                let wide = |c: u8| u32::from(c) * 1023 / 255;
                let [r, g, b, a] = [p[0], p[1], p[2], p[3]];
                let bytes = match fourcc {
                    Fourcc::Argb8888 | Fourcc::Xrgb8888 => [b, g, r, a],
                    Fourcc::Abgr8888 | Fourcc::Xbgr8888 => [r, g, b, a],
                    Fourcc::Xrgb2101010 => (wide(r) << 20 | wide(g) << 10 | wide(b)).to_le_bytes(),
                    Fourcc::Xbgr2101010 => (wide(b) << 20 | wide(g) << 10 | wide(r)).to_le_bytes(),
                    other => panic!("no writer for {other:?}"),
                };
                out.copy_from_slice(&bytes);
            }
        }
    }

    pub fn write_yuv(&mut self) {
        let (uv, stride) = self.planes[1];
        let wide = self.fourcc == Fourcc::P010;
        write_yuv(
            self.memory.bytes_mut(),
            self.size,
            uv as usize,
            stride as usize,
            wide,
        );
    }

    pub fn dmabuf_planes(&self) -> Vec<Plane> {
        let plane = |&(offset, stride): &(u32, u32)| Plane {
            fd: self.memory.dmabuf.try_clone().unwrap(),
            offset,
            stride,
        };
        self.planes.iter().map(plane).collect()
    }

    pub fn dmabuf(&self) -> Dmabuf {
        let format = Format {
            code: self.fourcc,
            modifier: Modifier::Linear,
        };
        Dmabuf::new(
            self.dmabuf_planes(),
            self.size,
            format,
            DmabufFlags::empty(),
            None,
        )
        .unwrap()
    }

    /// Its pixels as 8-bit RGBA with full alpha, top row first.
    pub fn read(&self) -> Vec<u8> {
        let (w, h) = (self.size.0 as usize, self.size.1 as usize);
        let mut out = Vec::with_capacity(w * h * 4);
        for line in self
            .memory
            .bytes()
            .chunks_exact(self.planes[0].1 as usize)
            .take(h)
        {
            for p in line[..w * 4].chunks_exact(4) {
                let [r, g, b] = match self.fourcc {
                    Fourcc::Xrgb8888 => [p[2], p[1], p[0]],
                    Fourcc::Xbgr8888 => [p[0], p[1], p[2]],
                    Fourcc::Xrgb2101010 => {
                        let v = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
                        [v >> 20, v >> 10, v].map(|c| (((c & 1023) * 255 + 511) / 1023) as u8)
                    }
                    other => panic!("no reader for {other:?}"),
                };
                out.extend([r, g, b, 255]);
            }
        }
        out
    }
}

/// Bars and gradients in narrow-range YUV. The colours change by several codes a pixel both ways, so
/// a plane that is read half a pixel off, or a wrong matrix, range or order, shows. The second plane
/// starts at `uv`; `wide` is P010.
pub fn write_yuv(bytes: &mut [u8], (w, h): (u32, u32), uv: usize, stride: usize, wide: bool) {
    let (w, h) = (w as usize, h as usize);
    let mut put = |at: usize, i: usize, v: usize| {
        if wide {
            // Ten bits at the top of sixteen.
            let v = ((v * 4) << 6) as u16;
            bytes[at + i * 2..at + i * 2 + 2].copy_from_slice(&v.to_le_bytes());
        } else {
            bytes[at + i] = v as u8;
        }
    };
    for y in 0..h {
        for x in 0..w {
            let luma = 16 + (x * 219 / w + (y / 16 % 2) * 40).min(219);
            put(y * stride, x, luma);
        }
    }
    for y in 0..h / 2 {
        for x in 0..w / 2 {
            put(uv + y * stride, x * 2, 60 + y * 2 * 130 / h);
            put(uv + y * stride, x * 2 + 1, 200 - x * 2 * 140 / w);
        }
    }
}

/// Client pixels with an edge every few pixels and, when `translucent`, an alpha ramp.
pub fn pixels((w, h): (u32, u32), translucent: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let a = if translucent { 40 + x * 200 / w } else { 255 };
            let rgb = if (x / 7 + y / 5) % 3 == 0 {
                [230, 120, 60]
            } else {
                [x * 255 / w, y * 255 / h, 140]
            };
            out.extend(rgb.map(|c| (c * a / 255) as u8));
            out.push(a as u8);
        }
    }
    out
}
