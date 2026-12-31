//! The keyboard of the window: what a key means in the person's own layout, and its repeats.

use std::fs::File;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::os::unix::fs::FileExt;
use std::time::{Duration, Instant};

use poise_wire::wire::Arg;
use xkbcommon::xkb;

use crate::client::Event;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    PageUp,
    PageDown,
    Enter,
    Escape,
    Backspace,
    Quit,
    Text(String),
}

#[derive(Default)]
pub struct Keys {
    state: Option<xkb::State>,
    /// Keys in a second, and the wait before the first one.
    pace: (u32, u32),
    held: Option<(u32, Key, Instant)>,
}

impl Keys {
    pub const fn held(&self) -> bool {
        self.held.is_some()
    }

    /// An event of `wl_keyboard`. Returns the key that was pressed.
    pub fn event(&mut self, e: &Event) -> Option<Key> {
        match &*e.name {
            "keymap" => self.state = keymap(e),
            "modifiers" => {
                let mods = (e.word(1), e.word(2), e.word(3), e.word(4));
                if let Some(state) = &mut self.state {
                    state.update_mask(mods.0, mods.1, mods.2, 0, 0, mods.3);
                }
            }
            "repeat_info" => self.pace = (e.word(0), e.word(1)),
            "leave" => self.held = None,
            "key" if e.word(3) == 1 => {
                let key = self.meaning(e.word(2))?;
                let first = Duration::from_millis(u64::from(self.pace.1));
                self.held = (self.pace.0 > 0 && key != Key::Enter && key != Key::Quit)
                    .then(|| (e.word(2), key.clone(), Instant::now() + first));
                return Some(key);
            }
            "key" if self.held.as_ref().is_some_and(|h| h.0 == e.word(2)) => self.held = None,
            _ => {}
        }
        None
    }

    /// The key that is held, when it is time for it again.
    pub fn repeat(&mut self) -> Option<Key> {
        let (_, key, next) = self.held.as_mut()?;
        if Instant::now() < *next {
            return None;
        }
        *next = Instant::now() + Duration::from_millis(u64::from(1000 / self.pace.0.max(1)));
        Some(key.clone())
    }

    fn meaning(&self, code: u32) -> Option<Key> {
        use xkb::keysyms as k;
        let state = self.state.as_ref()?;
        // Wayland counts from the kernel's numbers, xkb from X11's.
        let code = xkb::Keycode::new(code + 8);
        let control = state.mod_name_is_active(xkb::MOD_NAME_CTRL, xkb::STATE_MODS_EFFECTIVE);
        let sym = state.key_get_one_sym(code).raw();
        Some(match sym {
            k::KEY_Up => Key::Up,
            k::KEY_Down => Key::Down,
            k::KEY_Page_Up => Key::PageUp,
            k::KEY_Page_Down => Key::PageDown,
            k::KEY_Return | k::KEY_KP_Enter => Key::Enter,
            k::KEY_Escape => Key::Escape,
            k::KEY_BackSpace => Key::Backspace,
            k::KEY_q | k::KEY_w if control => Key::Quit,
            _ => {
                let text = state.key_get_utf8(code);
                let plain = !text.is_empty() && !text.chars().any(char::is_control);
                return plain.then_some(Key::Text(text));
            }
        })
    }
}

fn keymap(e: &Event) -> Option<xkb::State> {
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
