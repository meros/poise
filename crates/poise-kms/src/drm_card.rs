//! The kernel's side of a real card.

use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::time::Duration;

use drm::control::{
    AtomicCommitFlags, Device as _, PlaneType, RawResourceHandle, connector, crtc, framebuffer,
};
use drm::{ClientCapability, Device as _, DriverCapability};
use drm_ffi::{
    DRM_EVENT_FLIP_COMPLETE, DRM_MODE_OBJECT_CONNECTOR, DRM_MODE_OBJECT_CRTC,
    DRM_MODE_OBJECT_PLANE, DRM_MODE_PROP_BITMASK, DRM_MODE_PROP_BLOB, DRM_MODE_PROP_ENUM,
    DRM_MODE_PROP_RANGE, drm_mode_atomic, mode as ffi,
};
use poise_buffer::dmabuf::{DmabufFlags, Plane as BufferPlane};
use poise_buffer::{CardFile, Dmabuf, Format, FormatSet, Fourcc, Modifier, format};
use rustix::ioctl;

use crate::kernel::{Flip, Kernel};
use crate::plan::LINK_GOOD;
use crate::ports::{About, Port};
use crate::properties::{Kind, Objects, Plane, Property, named};
use crate::request::Request;

/// An open card with atomic commits.
///
/// No other code makes buffers on this open file: a buffer that comes back to the file it was made
/// on has the handle that its maker has, and closing it here would take it away there. GBM gets an
/// open file of its own.
#[derive(Debug)]
pub struct DrmCard(CardFile);

/// `DRM_IOCTL_MODE_ATOMIC`
const ATOMIC: ioctl::Opcode = ioctl::opcode::read_write::<drm_mode_atomic>(b'd', 0xBC);
/// `DRM_IOCTL_MODE_CLOSEFB`, with a `struct drm_mode_closefb`: the number, and a zero.
const CLOSEFB: ioctl::Opcode = ioctl::opcode::read_write::<[u32; 2]>(b'd', 0xD0);
/// `DRM_MODE_PROP_SIGNED_RANGE`: one of the types that are a number and no bit.
const SIGNED_RANGE: u32 = 2 << 6;

impl DrmCard {
    /// # Errors
    ///
    /// The card has no atomic commits, or is none.
    pub fn new(file: CardFile) -> io::Result<Self> {
        file.set_client_capability(ClientCapability::UniversalPlanes, true)?;
        file.set_client_capability(ClientCapability::Atomic, true)?;
        Ok(Self(file))
    }

    fn properties(
        &self,
        object: impl Into<RawResourceHandle>,
        kind: u32,
    ) -> io::Result<Vec<Property>> {
        let (mut ids, mut values) = (Vec::new(), Vec::new());
        let object = u32::from(object.into());
        ffi::get_properties(
            self.0.as_fd(),
            object,
            kind,
            Some(&mut ids),
            Some(&mut values),
        )?;
        let all = ids.into_iter().zip(values).map(|(id, value)| {
            let (mut limits, mut enums) = (Vec::new(), Vec::new());
            let info = ffi::get_property(self.0.as_fd(), id, Some(&mut limits), Some(&mut enums))?;
            let limit = |i| limits.get(i).copied().unwrap_or(0);
            let names = || enums.iter().map(|e| (text(&e.name), e.value)).collect();
            let kind = match info.flags {
                f if f & DRM_MODE_PROP_RANGE != 0 => Kind::Range(limit(0), limit(1)),
                f if f & DRM_MODE_PROP_ENUM != 0 => Kind::Enum(names()),
                f if f & DRM_MODE_PROP_BITMASK != 0 => Kind::Bits(names()),
                f if f & DRM_MODE_PROP_BLOB != 0 => Kind::Blob,
                f if f & SIGNED_RANGE != 0 => Kind::Signed(limit(0) as i64, limit(1) as i64),
                _ => Kind::Object,
            };
            Ok(Property {
                id,
                name: text(&info.name),
                kind,
                value,
            })
        });
        all.collect()
    }

    /// The formats of a plane with their layouts. `plain`: those that the kernel lists without.
    fn formats(&self, properties: &[Property], plain: &[u32], kind: PlaneType) -> FormatSet {
        let listed = named(properties, "IN_FORMATS").filter(|p| p.value != 0);
        let blob = listed.and_then(|p| self.0.get_property_blob(p.value).ok());
        if let Some(formats) = blob.and_then(|blob| in_formats(&blob)) {
            return formats;
        }
        // Without a list, every driver reads a linear cursor.
        let modifiers: &[_] = match kind {
            PlaneType::Cursor => &[Modifier::Invalid, Modifier::Linear],
            _ => &[Modifier::Invalid],
        };
        let codes = plain.iter().filter_map(|code| Fourcc::try_from(*code).ok());
        codes
            .flat_map(|code| {
                modifiers
                    .iter()
                    .map(move |&modifier| Format { code, modifier })
            })
            .collect()
    }
}

fn text(name: &[std::ffi::c_char]) -> String {
    let bytes = name.iter().map(|c| *c as u8).take_while(|c| *c != 0);
    String::from_utf8_lossy(&bytes.collect::<Vec<_>>()).into_owned()
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_ne_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

fn u64_at(data: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_ne_bytes(data.get(at..at + 8)?.try_into().ok()?))
}

/// `struct drm_format_modifier_blob`: for each layout, which of 64 formats from `offset` on have it.
fn in_formats(blob: &[u8]) -> Option<FormatSet> {
    let [formats, count, modifiers] = [12, 16, 20].map(|at| u32_at(blob, at));
    let (formats, modifiers) = (formats? as usize, modifiers? as usize);
    let mut all = Vec::new();
    for i in 0..count? as usize {
        let at = modifiers + i * 24;
        let (bits, offset) = (u64_at(blob, at)?, u32_at(blob, at + 8)? as usize);
        let modifier = Modifier::from(u64_at(blob, at + 16)?);
        for bit in (0..64).filter(|bit| bits & 1 << bit != 0) {
            let code = u32_at(blob, formats + (offset + bit) * 4)?;
            if let Ok(code) = Fourcc::try_from(code) {
                all.push(Format { code, modifier });
            }
        }
    }
    Some(all.into_iter().collect())
}

impl Kernel for DrmCard {
    fn objects(&self) -> io::Result<Objects> {
        let all = self.0.resource_handles()?;
        let mut objects = Objects::default();
        for &crtc in all.crtcs() {
            let properties = self.properties(crtc, DRM_MODE_OBJECT_CRTC)?;
            objects.crtcs.push((crtc, properties));
        }
        for &connector in all.connectors() {
            // One at the far end of a cable can go while we look.
            if let Ok(properties) = self.properties(connector, DRM_MODE_OBJECT_CONNECTOR) {
                objects.connectors.push((connector, properties));
            }
        }
        for id in self.0.plane_handles()? {
            let info = self.0.get_plane(id)?;
            let properties = self.properties(id, DRM_MODE_OBJECT_PLANE)?;
            let kind = match named(&properties, "type").map(|p| p.value as u32) {
                Some(drm_ffi::DRM_PLANE_TYPE_PRIMARY) => PlaneType::Primary,
                Some(drm_ffi::DRM_PLANE_TYPE_CURSOR) => PlaneType::Cursor,
                _ => PlaneType::Overlay,
            };
            let plane = Plane {
                id,
                kind,
                crtcs: all.filter_crtcs(info.possible_crtcs()),
                formats: self.formats(&properties, info.formats(), kind),
            };
            objects.planes.push((plane, properties));
        }
        Ok(objects)
    }

    fn about(&self) -> About {
        let driver = self.0.get_driver();
        let can = |what| self.0.get_driver_capability(what);
        // 64 where the driver does not say.
        let size = |of| can(of).map_or(64, |v| v as u32);
        About {
            driver: driver.map_or_else(|_| String::new(), |d| d.name().to_string_lossy().into()),
            pointer: (
                size(DriverCapability::CursorWidth),
                size(DriverCapability::CursorHeight),
            ),
            tears: can(DriverCapability::AtomicASyncPageFlip).is_ok_and(|v| v != 0),
        }
    }

    fn port(&self, id: connector::Handle, look: bool) -> io::Result<Port> {
        let info = self.0.get_connector(id, look)?;
        let all = self.properties(id, DRM_MODE_OBJECT_CONNECTOR);
        let all = all.unwrap_or_default();
        let value = |name| named(&all, name).map(|p| p.value);
        let resources = self.0.resource_handles()?;
        let mut screens = Vec::new();
        for encoder in info.encoders() {
            let encoder = self.0.get_encoder(*encoder);
            for screen in encoder.map_or_else(
                |_| Vec::new(),
                |e| resources.filter_crtcs(e.possible_crtcs()),
            ) {
                if !screens.contains(&screen) {
                    screens.push(screen);
                }
            }
        }
        let current = info.current_encoder();
        let current = current.and_then(|e| self.0.get_encoder(e).ok());
        let edid = value("EDID").filter(|&id| id != 0);
        Ok(Port {
            id,
            name: format!("{}-{}", info.interface().as_str(), info.interface_id()),
            connected: info.state() == connector::State::Connected,
            modes: info.modes().to_vec(),
            millimetres: info.size(),
            screens,
            screen: current.and_then(|e| e.crtc()),
            link_good: value("link-status").map(|v| v == LINK_GOOD),
            varies: value("vrr_capable") == Some(1),
            edid: edid.and_then(|id| self.0.get_property_blob(id).ok()),
        })
    }

    fn old_gamma_steps(&self, screen: crtc::Handle) -> u32 {
        self.0.get_crtc(screen).map_or(0, |c| c.gamma_length())
    }

    /// The file keeps no handle of it: one on the file that `poise-host` keeps would outlive a killed
    /// Poise.
    fn pointer_picture(&self, size: (u32, u32), argb: &[u8]) -> io::Result<Dmabuf> {
        use drm::buffer::Buffer as _;
        let file = &self.0;
        let mut memory = file.create_dumb_buffer(size, Fourcc::Argb8888, 32)?;
        let stride = memory.pitch();
        let filled = (|| {
            let row = size.0 as usize * 4;
            let mut map = file.map_dumb_buffer(&mut memory)?;
            for (to, from) in map.chunks_mut(stride as usize).zip(argb.chunks_exact(row)) {
                to[..row].copy_from_slice(from);
            }
            Ok::<_, io::Error>(())
        })();
        let flags = drm_ffi::DRM_CLOEXEC | drm_ffi::DRM_RDWR;
        let exported = filled.and_then(|()| file.buffer_to_prime_fd(memory.handle(), flags));
        let _ = file.destroy_dumb_buffer(memory);
        let plane = BufferPlane {
            fd: exported?,
            offset: 0,
            stride,
        };
        let format = Format {
            code: Fourcc::Argb8888,
            modifier: Modifier::Invalid,
        };
        Dmabuf::new(vec![plane], size, format, DmabufFlags::empty(), file.node())
    }

    fn create_blob(&self, data: &[u8]) -> io::Result<u64> {
        // The kernel only reads it.
        let blob = ffi::create_property_blob(self.0.as_fd(), &mut data.to_vec())?;
        Ok(blob.blob_id.into())
    }

    fn destroy_blob(&self, id: u64) -> io::Result<()> {
        self.0.destroy_property_blob(id)
    }

    fn blob(&self, id: u64) -> io::Result<Vec<u8>> {
        self.0.get_property_blob(id)
    }

    fn add_framebuffer(&self, buffer: &Dmabuf, opaque: bool) -> io::Result<framebuffer::Handle> {
        let (mut handles, mut pitches, mut offsets) = ([0; 4], [0; 4], [0; 4]);
        let mut modifiers = [0; 4];
        let Format { mut code, modifier } = buffer.format();
        if opaque {
            code = format::without_alpha(code).unwrap_or(code);
        }
        let named = modifier != Modifier::Invalid;
        let mut opened = Ok(());
        for (i, plane) in buffer.planes().iter().enumerate() {
            match drm_ffi::gem::fd_to_handle(self.0.as_fd(), plane.fd.as_fd()) {
                Ok(got) => handles[i] = got.handle,
                Err(err) => {
                    opened = Err(err);
                    break;
                }
            }
            (pitches[i], offsets[i]) = (plane.stride, plane.offset);
            modifiers[i] = if named { modifier.into() } else { 0 };
        }
        let made = opened.and_then(|()| {
            let (width, height) = buffer.size();
            let flags = if named {
                drm_ffi::DRM_MODE_FB_MODIFIERS
            } else {
                0
            };
            ffi::add_fb2(
                self.0.as_fd(),
                width,
                height,
                code as u32,
                &handles,
                &pitches,
                &offsets,
                &modifiers,
                flags,
            )
        });
        // The framebuffer holds the memory. Planes in one memory have one handle.
        for (i, handle) in handles.iter().enumerate() {
            if *handle != 0 && !handles[..i].contains(handle) {
                let _ = drm_ffi::gem::close(self.0.as_fd(), *handle);
            }
        }
        drm::control::from_u32(made?.fb_id)
            .ok_or_else(|| io::Error::other("a framebuffer without a number"))
    }

    fn remove_framebuffer(&self, id: framebuffer::Handle) -> io::Result<()> {
        self.0.destroy_framebuffer(id)
    }

    fn framebuffers(&self) -> io::Result<Vec<framebuffer::Handle>> {
        Ok(self.0.resource_handles()?.framebuffers().to_vec())
    }

    fn close_framebuffer(&self, id: framebuffer::Handle) -> io::Result<()> {
        let mut close = [u32::from(id), 0];
        loop {
            // SAFETY: the ioctl's struct, which outlives the call.
            let answer =
                unsafe { ioctl::ioctl(&self.0, ioctl::Updater::<CLOSEFB, _>::new(&mut close)) };
            match answer {
                Err(rustix::io::Errno::INTR) => {}
                answer => return Ok(answer?),
            }
        }
    }

    fn commit(&self, request: &Request, flags: AtomicCommitFlags, number: u64) -> io::Result<()> {
        let mut atomic = drm_mode_atomic {
            flags: flags.bits(),
            count_objs: request.objects.len() as u32,
            objs_ptr: request.objects.as_ptr() as u64,
            count_props_ptr: request.counts.as_ptr() as u64,
            props_ptr: request.properties.as_ptr() as u64,
            prop_values_ptr: request.values.as_ptr() as u64,
            user_data: number,
            ..Default::default()
        };
        loop {
            // SAFETY: the ioctl's struct. Its pointers are to as many numbers as it says, which
            // outlive the call, and the kernel only reads them.
            let answer =
                unsafe { ioctl::ioctl(&self.0, ioctl::Updater::<ATOMIC, _>::new(&mut atomic)) };
            match answer {
                Err(rustix::io::Errno::INTR) => {}
                answer => return Ok(answer?),
            }
        }
    }

    fn flips(&self, out: &mut Vec<Flip>) -> io::Result<()> {
        use rustix::event::{PollFd, PollFlags, Timespec, poll};
        // The kernel gives whole events only.
        let mut buffer = [0; 1024];
        loop {
            let now = Timespec::default();
            if poll(&mut [PollFd::new(&self.0, PollFlags::IN)], Some(&now))? == 0 {
                return Ok(());
            }
            let length = rustix::io::read(&self.0, &mut buffer)?;
            if length == 0 {
                return Ok(());
            }
            read_flips(&buffer[..length], out);
        }
    }

    fn news(&self) -> io::Result<OwnedFd> {
        self.0.as_fd().try_clone_to_owned()
    }
}

/// `struct drm_event`, and `struct drm_event_vblank` where a flip is done.
fn read_flips(mut data: &[u8], out: &mut Vec<Flip>) {
    while let (Some(kind), Some(length)) = (u32_at(data, 0), u32_at(data, 4)) {
        let length = length as usize;
        if length < 8 || length > data.len() {
            return;
        }
        let (event, rest) = data.split_at(length);
        data = rest;
        if kind != DRM_EVENT_FLIP_COMPLETE {
            continue;
        }
        let number = |at| u32_at(event, at).unwrap_or(0);
        if let (Some(user_data), Some(crtc)) = (
            u64_at(event, 8),
            drm::control::from_u32::<crtc::Handle>(number(28)),
        ) {
            out.push(Flip {
                number: user_data,
                crtc,
                at: Duration::new(number(16).into(), number(20).saturating_mul(1000)),
                sequence: number(24),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(kind: u32, number: u64, rest: [u32; 4]) -> Vec<u8> {
        let mut data = [kind, 32].map(u32::to_ne_bytes).concat();
        data.extend(number.to_ne_bytes());
        data.extend(rest.map(u32::to_ne_bytes).as_flattened());
        data
    }

    #[test]
    fn flips_among_other_events() {
        let mut data = event(1, 5, [1, 2, 3, 4]);
        data.extend(event(
            DRM_EVENT_FLIP_COMPLETE,
            7 << 32 | 1,
            [12, 345, 99, 55],
        ));
        data.extend([0; 3]);
        let mut flips = Vec::new();
        read_flips(&data, &mut flips);
        let flip = Flip {
            number: 7 << 32 | 1,
            crtc: drm::control::from_u32(55).expect("a number"),
            at: Duration::from_micros(12_000_345),
            sequence: 99,
        };
        assert_eq!(flips, [flip]);
        // One that says nothing sensible of its length ends it.
        read_flips(&[0; 64], &mut flips);
        assert_eq!(flips.len(), 1);
    }

    #[test]
    fn formats_with_their_layouts() {
        let mut blob: Vec<u8> = [1, 0, 2, 24, 1, 32].map(u32::to_ne_bytes).concat();
        blob.extend(
            [Fourcc::Xrgb8888 as u32, Fourcc::Argb8888 as u32]
                .map(u32::to_ne_bytes)
                .concat(),
        );
        blob.extend(0b10_u64.to_ne_bytes());
        blob.extend([0; 8]);
        blob.extend(u64::from(Modifier::I915_x_tiled).to_ne_bytes());
        let formats = in_formats(&blob).expect("a list");
        let (code, modifier) = (Fourcc::Argb8888, Modifier::I915_x_tiled);
        assert_eq!(
            formats.iter().collect::<Vec<_>>(),
            [&Format { code, modifier }]
        );
        assert!(in_formats(&blob[..50]).is_none(), "cut off");
    }
}
