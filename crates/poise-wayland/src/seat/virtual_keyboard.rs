//! `zwp_virtual_keyboard_v1`: an app types, such as a keyboard on the screen, a script (wtype), or an input
//! method that hands on a key that it does not want.
//!
//! What it types goes the way of real keys: the host decides who gets it, and says so with
//! [`Clients::key`].

use std::fs::File;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt as _;

use wayland_server::protocol::wl_keyboard::KeymapFormat;
use wayland_server::{DataInit, Resource as _};

use super::keyboard::{KeyModifiers, KeyboardId};
use crate::dispatch::{Audience, Call, Global, Host, Interface, Plain};
use crate::{ClientEvent, Clients, InputEvent};

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_protocols_misc::zwp_virtual_keyboard_v1::server::{
        zwp_virtual_keyboard_manager_v1::{self, ZwpVirtualKeyboardManagerV1},
        zwp_virtual_keyboard_v1::{self, ZwpVirtualKeyboardV1},
    };
}

/// Real keymaps have less than 100 KB.
const LARGEST_KEYMAP: usize = 16 * 1024 * 1024;

#[derive(Debug, Default)]
pub(crate) struct VirtualKeyboards {
    /// The number of the newest one.
    last: u32,
    /// Of those that typed: when they did so last, by their own clock.
    typed: Vec<(KeyboardId, u32)>,
}

impl VirtualKeyboards {
    fn typed(&mut self, keyboard: KeyboardId, time_ms: u32) {
        match self.typed.iter_mut().find(|(k, _)| *k == keyboard) {
            Some((_, last)) => *last = time_ms,
            None => self.typed.push((keyboard, time_ms)),
        }
    }

    fn forget(&mut self, keyboard: KeyboardId) -> u32 {
        let at = self.typed.iter().position(|(k, _)| *k == keyboard);
        at.map_or(0, |at| self.typed.swap_remove(at).1)
    }
}

/// The keymap in the file of an app.
///
/// It is read, not mapped: an app that says too large a size, or cuts the file later, would end Poise with
/// SIGBUS.
fn read_keymap(file: OwnedFd, size: usize) -> io::Result<String> {
    let file = File::from(file);
    if size > LARGEST_KEYMAP || size as u64 > file.metadata()?.len() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut text = vec![0; size];
    file.read_exact_at(&mut text, 0)?;
    let end = text.iter().position(|b| *b == 0).unwrap_or(size);
    text.truncate(end);
    String::from_utf8(text).map_err(|_| io::ErrorKind::InvalidData.into())
}

impl Global for wire::ZwpVirtualKeyboardManagerV1 {
    const VERSION: u32 = 1;
    /// Who types can do everything.
    const AUDIENCE: Audience = Audience::Trusted;
}

impl Interface for wire::ZwpVirtualKeyboardManagerV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::zwp_virtual_keyboard_manager_v1::Request;
        if let Request::CreateVirtualKeyboard { id, .. } = request {
            let keyboards = &mut call.clients.virtual_keyboards;
            keyboards.last += 1;
            H::init(new, id, KeyboardId(keyboards.last));
        }
        None
    }
}

impl Interface for wire::ZwpVirtualKeyboardV1 {
    type Data = KeyboardId;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::zwp_virtual_keyboard_v1::{Error, Request};
        let (clients, keyboard) = (call.clients, *call.data);
        let no_keymap = !clients.keyboard.has_keymap(keyboard);
        let event = match request {
            // Of another kind there is none that anybody could read.
            Request::Keymap { format, fd, size } if format == KeymapFormat::XkbV1 as u32 => {
                let keymap = read_keymap(fd, size as usize).ok()?;
                InputEvent::VirtualKeymap { keyboard, keymap }
            }
            Request::Key { .. } | Request::Modifiers { .. } if no_keymap => {
                (call.object).post_error(Error::NoKeymap, "it has no keymap yet");
                return None;
            }
            Request::Key { time, key, state } => {
                clients.virtual_keyboards.typed(keyboard, time);
                InputEvent::VirtualKey {
                    keyboard,
                    key,
                    pressed: state == 1,
                    time_ms: time,
                }
            }
            Request::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
            } => InputEvent::VirtualModifiers {
                keyboard,
                modifiers: KeyModifiers {
                    held: mods_depressed,
                    latched: mods_latched,
                    locked: mods_locked,
                    layout: group,
                },
            },
            _ => return None,
        };
        Some(event.into())
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        _: &Self,
        keyboard: &KeyboardId,
    ) -> Option<ClientEvent> {
        let typed_last = clients.virtual_keyboards.forget(*keyboard);
        let was_there = clients.keyboard.has_keymap(*keyboard);
        clients.keyboard.drop_source(*keyboard, typed_last);
        was_there.then(|| InputEvent::VirtualKeyboardGone(*keyboard).into())
    }
}
