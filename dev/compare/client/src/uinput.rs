//! Virtual input devices through `/dev/uinput`: a keyboard and an absolute pointer, so the key
//! presses and the drag come in through libinput like real hardware, the same for every
//! compositor.
//!
//! Every compositor on the active VT reads these devices. Never create them while the owner's
//! own session is the active one (the vkms tests run with `--no-uinput`).

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;

const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_ABS: u16 = 3;
const SYN_REPORT: u16 = 0;
pub const KEY_SPACE: u16 = 57;
pub const KEY_LEFTMETA: u16 = 125;
const BTN_LEFT: u16 = 0x110;
const BTN_RIGHT: u16 = 0x111;
const BTN_MIDDLE: u16 = 0x112;
const ABS_X: u16 = 0;
const ABS_Y: u16 = 1;
pub const ABS_MAX: i32 = 65535;
const BUS_VIRTUAL: u16 = 0x06;

// _IOW('U', n, T) = (1 << 30) | (size << 16) | ('U' << 8) | n
const fn iow(n: u64, size: u64) -> u64 {
    (1 << 30) | (size << 16) | ((b'U' as u64) << 8) | n
}
const UI_DEV_CREATE: u64 = (b'U' as u64) << 8 | 1;
const UI_DEV_DESTROY: u64 = (b'U' as u64) << 8 | 2;
const UI_DEV_SETUP: u64 = iow(3, std::mem::size_of::<UinputSetup>() as u64);
const UI_ABS_SETUP: u64 = iow(4, std::mem::size_of::<UinputAbsSetup>() as u64);
const UI_SET_EVBIT: u64 = iow(100, 4);
const UI_SET_KEYBIT: u64 = iow(101, 4);
const UI_SET_ABSBIT: u64 = iow(103, 4);

#[repr(C)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
struct UinputSetup {
    id: InputId,
    name: [u8; 80],
    ff_effects_max: u32,
}

#[repr(C)]
struct InputAbsinfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

#[repr(C)]
struct UinputAbsSetup {
    code: u16,
    absinfo: InputAbsinfo,
}

#[repr(C)]
struct InputEvent {
    time: libc::timeval,
    kind: u16,
    code: u16,
    value: i32,
}

pub struct Device {
    file: File,
}

fn ioctl(file: &File, req: u64, arg: libc::c_ulong) -> io::Result<()> {
    // SAFETY: the uinput ioctls above take an int or a pointer to the matching repr(C) struct.
    let r = unsafe { libc::ioctl(file.as_raw_fd(), req as _, arg) };
    if r < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

impl Device {
    fn create(
        name: &str,
        product: u16,
        setup: impl FnOnce(&File) -> io::Result<()>,
    ) -> io::Result<Self> {
        let file = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open("/dev/uinput")?;
        setup(&file)?;
        let mut s = UinputSetup {
            id: InputId {
                bustype: BUS_VIRTUAL,
                vendor: 0x1d6b,
                product,
                version: 1,
            },
            name: [0; 80],
            ff_effects_max: 0,
        };
        let n = name.len().min(79);
        s.name[..n].copy_from_slice(&name.as_bytes()[..n]);
        ioctl(&file, UI_DEV_SETUP, &raw const s as libc::c_ulong)?;
        ioctl(&file, UI_DEV_CREATE, 0)?;
        Ok(Self { file })
    }

    /// A keyboard with the first 128 key codes (udev and libinput then see a full keyboard).
    pub fn keyboard() -> io::Result<Self> {
        Self::create("poise-compare keyboard", 0x0c01, |f| {
            ioctl(f, UI_SET_EVBIT, EV_KEY.into())?;
            for k in 1..128u64 {
                ioctl(f, UI_SET_KEYBIT, k as libc::c_ulong)?;
            }
            Ok(())
        })
    }

    /// An absolute pointer with three buttons over the whole output layout, like a VM tablet:
    /// a position needs no knowledge of pointer acceleration.
    pub fn abs_pointer() -> io::Result<Self> {
        Self::create("poise-compare pointer", 0x0c02, |f| {
            ioctl(f, UI_SET_EVBIT, EV_KEY.into())?;
            for b in [BTN_LEFT, BTN_RIGHT, BTN_MIDDLE] {
                ioctl(f, UI_SET_KEYBIT, b.into())?;
            }
            ioctl(f, UI_SET_EVBIT, EV_ABS.into())?;
            for code in [ABS_X, ABS_Y] {
                ioctl(f, UI_SET_ABSBIT, code.into())?;
                let a = UinputAbsSetup {
                    code,
                    absinfo: InputAbsinfo {
                        value: ABS_MAX / 2,
                        minimum: 0,
                        maximum: ABS_MAX,
                        fuzz: 0,
                        flat: 0,
                        resolution: 0,
                    },
                };
                ioctl(f, UI_ABS_SETUP, &raw const a as libc::c_ulong)?;
            }
            Ok(())
        })
    }

    fn emit(&mut self, events: &[(u16, u16, i32)]) -> io::Result<()> {
        let mut buf = Vec::with_capacity((events.len() + 1) * std::mem::size_of::<InputEvent>());
        for &(kind, code, value) in events.iter().chain([&(EV_SYN, SYN_REPORT, 0)]) {
            let e = InputEvent {
                time: libc::timeval {
                    tv_sec: 0,
                    tv_usec: 0,
                },
                kind,
                code,
                value,
            };
            // SAFETY: InputEvent is repr(C) plain data.
            let bytes = unsafe {
                std::slice::from_raw_parts(
                    (&raw const e).cast::<u8>(),
                    std::mem::size_of::<InputEvent>(),
                )
            };
            buf.extend_from_slice(bytes);
        }
        self.file.write_all(&buf)
    }

    pub fn key(&mut self, code: u16, down: bool) -> io::Result<()> {
        self.emit(&[(EV_KEY, code, i32::from(down))])
    }

    pub fn button_left(&mut self, down: bool) -> io::Result<()> {
        self.emit(&[(EV_KEY, BTN_LEFT, i32::from(down))])
    }

    /// Move to `(x, y)` in `0..=ABS_MAX` of the layout.
    pub fn move_abs(&mut self, x: i32, y: i32) -> io::Result<()> {
        self.emit(&[
            (EV_ABS, ABS_X, x.clamp(0, ABS_MAX)),
            (EV_ABS, ABS_Y, y.clamp(0, ABS_MAX)),
        ])
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        let _ = ioctl(&self.file, UI_DEV_DESTROY, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctl_numbers_match_linux_uinput_h() {
        assert_eq!(std::mem::size_of::<UinputSetup>(), 92);
        assert_eq!(std::mem::size_of::<UinputAbsSetup>(), 28);
        assert_eq!(UI_DEV_SETUP, 0x405c_5503);
        assert_eq!(UI_ABS_SETUP, 0x401c_5504);
        assert_eq!(UI_SET_EVBIT, 0x4004_5564);
        assert_eq!(UI_DEV_CREATE, 0x5501);
        assert_eq!(std::mem::size_of::<InputEvent>(), 24);
    }
}
