//! What the keys mean, as a text that xkb reads, and the file that apps get it in.

use std::cell::OnceCell;
use std::ffi::CString;
use std::fmt;
use std::fs::File;
use std::io::{self, Seek as _, Write as _};
use std::os::fd::{AsFd as _, BorrowedFd};
use std::rc::Rc;

use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, memfd_create};
use wayland_server::protocol::wl_keyboard::KeymapFormat;

/// A clone is the same keymap. Two that were made are never equal, whatever they say.
#[derive(Clone)]
pub(super) struct Keymap(Rc<Inner>);

struct Inner {
    text: CString,
    /// For all apps that only read it. Made with the first one.
    shared: OnceCell<File>,
}

impl PartialEq for Keymap {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for Keymap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Keymap({} bytes)", self.0.text.as_bytes().len())
    }
}

/// Who may write to the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum For {
    /// Nobody: one file for all.
    Readers,
    /// The app, which gets one of its own.
    One,
}

impl Keymap {
    pub(super) fn new(text: &str) -> Self {
        // xkb writes no zero. What follows one, nobody would read.
        let text = text.split('\0').next().unwrap_or_default();
        let text = CString::new(text).unwrap_or_default();
        Self(Rc::new(Inner {
            text,
            shared: OnceCell::new(),
        }))
    }

    pub(super) fn says(&self, text: &str) -> bool {
        self.0.text.as_bytes() == text.as_bytes()
    }

    pub(super) fn send(&self, whom: For, send: impl FnOnce(KeymapFormat, BorrowedFd<'_>, u32)) {
        let size = self.0.text.as_bytes_with_nul().len() as u32;
        // Without a file there is no memory either. The app goes on with what it has.
        if whom == For::Readers {
            if self.0.shared.get().is_none()
                && let Ok(file) = self.file(true)
            {
                let _ = self.0.shared.set(file);
            }
            if let Some(file) = self.0.shared.get() {
                send(KeymapFormat::XkbV1, file.as_fd(), size);
            }
        } else if let Ok(file) = self.file(false) {
            send(KeymapFormat::XkbV1, file.as_fd(), size);
        }
    }

    fn file(&self, sealed: bool) -> io::Result<File> {
        let flags = MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING;
        let mut file = File::from(memfd_create("keymap", flags)?);
        file.write_all(self.0.text.as_bytes_with_nul())?;
        file.rewind()?;
        if sealed {
            let seals = SealFlags::SHRINK | SealFlags::GROW | SealFlags::WRITE | SealFlags::SEAL;
            fcntl_add_seals(&file, seals)?;
        }
        Ok(file)
    }
}
