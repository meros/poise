//! What the keyboard is: its keymap, its repeat, and which modifiers are on.
//!
//! Until `wl_keyboard` comes here too (#289), only the input method hears of it from here.

use std::ffi::CString;
use std::fs::File;
use std::io::{self, Write as _};
use std::os::fd::{AsFd as _, BorrowedFd};

use poise_types::SurfaceId;
use rustix::fs::{MemfdFlags, memfd_create};
use wayland_server::Resource as _;
use wayland_server::protocol::wl_keyboard::KeymapFormat;

use crate::dispatch::Host;
use crate::{Clients, Serial};

/// Which modifiers are on, as bits of the keymap, and its layout.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeyModifiers {
    pub held: u32,
    /// For the next key.
    pub latched: u32,
    pub locked: u32,
    pub layout: u32,
}

impl KeyModifiers {
    pub(super) const fn words(self) -> [u32; 4] {
        [self.held, self.latched, self.locked, self.layout]
    }
}

#[derive(Debug, Default)]
pub(crate) struct Keyboard {
    /// As the apps read it. `None` only before the host said one.
    keymap: Option<CString>,
    /// Keys in a second, and the milliseconds before the first one.
    repeat: (i32, i32),
    modifiers: KeyModifiers,
}

impl Keyboard {
    pub(super) const fn repeat(&self) -> (i32, i32) {
        self.repeat
    }

    pub(super) const fn modifiers(&self) -> KeyModifiers {
        self.modifiers
    }

    /// Each app gets a file of its own, which it may write to.
    pub(super) fn send_keymap(&self, send: impl FnOnce(KeymapFormat, BorrowedFd<'_>, u32)) {
        let Some(keymap) = &self.keymap else {
            return;
        };
        let text = keymap.as_bytes_with_nul();
        let file = || -> io::Result<File> {
            let mut file = File::from(memfd_create("keymap", MemfdFlags::CLOEXEC)?);
            file.write_all(text)?;
            Ok(file)
        };
        // Without a file there is no memory either. The app goes on with what it has.
        if let Ok(file) = file() {
            send(KeymapFormat::XkbV1, file.as_fd(), text.len() as u32);
        }
    }
}

impl<H> Clients<H> {
    /// The keyboard has this keymap now, in the text format of xkb. Its modifiers are to follow.
    pub fn set_keymap(&mut self, keymap: &str) {
        if (self.keyboard.keymap.as_ref()).is_some_and(|k| k.as_bytes() == keymap.as_bytes()) {
            return;
        }
        // xkb writes no zero.
        self.keyboard.keymap = CString::new(keymap).ok();
        self.input_method.keymap_changed(&self.keyboard);
    }

    /// A key that stays down comes `rate` times a second, after `delay_ms`.
    pub fn set_repeat(&mut self, rate: i32, delay_ms: i32) {
        let now = (rate, delay_ms);
        if std::mem::replace(&mut self.keyboard.repeat, now) != now {
            self.input_method.repeat_changed(now);
        }
    }

    /// These modifiers are on. Nobody but the lock hears of them behind it.
    pub fn modifiers(&mut self, now: KeyModifiers) {
        self.keyboard.modifiers = now;
        if !self.is_locked() {
            self.input_method.modifiers_changed(now);
        }
    }
}

impl<H: Host> Clients<H> {
    /// The keyboard went to `to`, or nowhere. `serial`: what the app heard with it.
    pub fn focus_keyboard(&mut self, to: Option<SurfaceId>, serial: Serial, now_ms: u64) {
        let app = |surface| Some((surface, self.surfaces.object(surface)?.client()?.id()));
        let to = to.and_then(app);
        self.focus_text(to.clone());
        // Who can read the lock screen should not read what was copied before it.
        let locked = |surface| {
            self.surfaces
                .look(surface)
                .is_some_and(|s| s.lock.is_some())
        };
        let app = to.filter(|(surface, _)| !locked(*surface));
        self.focus_copies(app.map(|(_, app)| app), serial, now_ms);
    }
}
