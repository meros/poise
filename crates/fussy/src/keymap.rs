//! Keymaps: made from the name of a layout, and read from what a compositor sends.

use std::fs::File;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::os::unix::fs::FileExt;

use poise_wire::wire::Arg;
use xkbcommon::xkb;

use crate::client::Event;

/// The keymap of a layout, as text.
#[must_use]
pub fn layout(name: &str) -> String {
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let flags = xkb::KEYMAP_COMPILE_NO_FLAGS;
    let made = xkb::Keymap::new_from_names(&context, "", "", name, "", None, flags);
    made.map(|m| m.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1))
        .unwrap_or_default()
}

/// What the keys mean, from a `wl_keyboard.keymap`.
#[must_use]
pub fn read(e: &Event) -> Option<xkb::State> {
    let Arg::Fd(fd) = &e.args[1] else {
        return None;
    };
    // SAFETY: the descriptor is open as long as the event.
    let borrowed = unsafe { BorrowedFd::borrow_raw(fd.as_raw_fd()) };
    let file = File::from(borrowed.try_clone_to_owned().ok()?);
    // Read and not mapped: a file that is shorter than the compositor says must not end us.
    let mut bytes = vec![0; e.word(2) as usize];
    file.read_exact_at(&mut bytes, 0).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let keymap = xkb::Keymap::new_from_string(
        &context,
        text.trim_end_matches('\0').to_owned(),
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )?;
    Some(xkb::State::new(&keymap))
}
